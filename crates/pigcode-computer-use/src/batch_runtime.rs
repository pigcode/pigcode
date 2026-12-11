//! Codex-parity single-turn batch execution runtime (`computer_run`).
//!
//! Enforces:
//! - Exclusive desktop RAII lease per target;
//! - Pre-step kill-switch & hardware takeover check;
//! - Pre-action live target inspection + layered deny-wins policy check (anti-race);
//! - Pluggable [`ApprovalGate`] (ready to wire directly to Host `ApprovalBridge` after Phase 0 rebase);
//! - Stop-on-first-failure with canonical backfill for all remaining actions;
//! - Guarded screenshot byte budgeting (`<= 4 MiB` per batch response) and redacted JSONL audit trail.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::backend::{
    ActionReceipt, BackendError, BoxFuture, CaptureFreshness, CaptureScope, PlatformBackend,
};
use crate::geometry::{CaptureTransform, RectU32};
use crate::imaging::{
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_LONG_EDGE, DEFAULT_MAX_TOOL_RESPONSE_BYTES,
    EncodedScreenshot, crop_rgba, encode_screenshot_guarded, redact_rectangles_rgba,
};
use crate::policy::{AppIdentity, PolicyDecision, PolicyEngine, RiskLevel};
use crate::screenshot_reference::{FrameContext, FrameReference, FrameReferences};
use crate::session_guard::{AuditEntry, AuditLogger, DesktopLeaseManager, KillSwitch};
use crate::types::{
    AxNode, AxTreeDiff, ComputerAction, MouseButton, ReturnStateMode, ScrollDirection,
    TargetContext, compute_ax_diff,
};
use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus, normalize_visual_thread_id};

/// Canonical backfill text returned for unexecuted steps after a batch step fails (matches Anthropic/Codex batch semantics).
pub const NOT_EXECUTED_AFTER_FAILURE_MSG: &str =
    "Not executed: an earlier computer action in this turn failed.";

/// Prompt details sent to the Host approval bridge when first-use app consent or L3 confirmation is required.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalPrompt {
    pub thread_id: String,
    pub run_id: String,
    pub action_kind: String,
    pub risk_level: RiskLevel,
    pub app_identity: Option<AppIdentity>,
    pub summary: String,
    pub can_persist_app_grant: bool,
}

/// Resolution returned by the Host approval gate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalOutcome {
    AllowOnce,
    AllowForSession,
    Deny,
}

/// Pluggable approval callback wired to Host `ApprovalBridge` once Phase 0 lands.
pub trait ApprovalGate: Send + Sync {
    fn is_cancelled(&self) -> bool {
        false
    }

    /// True when the active run is in Plan Mode (mutating desktop actions must be blocked).
    fn is_plan_mode(&self) -> bool {
        false
    }

    fn request_approval<'a>(
        &'a self,
        prompt: ApprovalPrompt,
    ) -> BoxFuture<'a, Result<ApprovalOutcome, String>>;
}

/// Single-turn batch execution request (analogous to Codex `cua_repl` turn batch).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchRequest {
    pub title: String,
    pub thread_id: String,
    pub run_id: String,
    pub desktop_target: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    pub actions: Vec<ComputerAction>,
    #[serde(default = "default_max_long_edge")]
    pub max_long_edge: u32,
    #[serde(default = "default_max_total_image_bytes")]
    pub max_total_image_bytes: usize,
    /// Optional post-batch Accessibility observation returned alongside the step receipts.
    #[serde(default, alias = "returnState")]
    pub return_state: ReturnStateMode,
}

const fn default_max_long_edge() -> u32 {
    DEFAULT_MAX_LONG_EDGE
}

const fn default_max_total_image_bytes() -> usize {
    DEFAULT_MAX_TOOL_RESPONSE_BYTES
}

/// Result of a single step inside a [`BatchExecutionReport`].
#[derive(Debug, Clone)]
pub struct BatchStepOutcome {
    pub index: usize,
    pub action_kind: String,
    pub ok: bool,
    pub skipped: bool,
    pub text: String,
    pub screenshot: Option<EncodedScreenshot>,
    pub receipt: ActionReceipt,
    pub capture_freshness: Option<CaptureFreshness>,
    pub capture_scope: Option<CaptureScope>,
    pub screenshot_id: Option<String>,
}

struct StepFailure {
    message: String,
    receipt: ActionReceipt,
}

impl StepFailure {
    fn blocked(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            receipt: ActionReceipt::blocked(),
        }
    }

    fn reobserve(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            receipt: ActionReceipt::new(
                crate::ActionDelivery::NotDelivered,
                crate::ActionRetry::ObserveFirst,
            ),
        }
    }

    fn from_backend_error(err: BackendError) -> Self {
        let receipt = err.failed_action_receipt();
        Self {
            message: err.to_string(),
            receipt,
        }
    }
}

impl From<String> for StepFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            receipt: ActionReceipt::not_delivered(),
        }
    }
}

/// Aggregated report folded cleanly into a Codex-style `Used computer · N actions · M failed` cell.
#[derive(Debug, Clone)]
pub struct BatchExecutionReport {
    pub title: String,
    pub total_actions: usize,
    pub succeeded_actions: usize,
    pub failed_actions: usize,
    pub skipped_actions: usize,
    pub first_error_line: Option<String>,
    pub partial_observation: bool,
    pub steps: Vec<BatchStepOutcome>,
    /// Optional post-batch Accessibility snapshot/diff requested via [`BatchRequest::return_state`].
    pub post_state: Option<AxTreeDiff>,
}

/// Stateful Computer Use batch runtime orchestrating backend, policy, lease, kill-switch, and audit log.
pub struct BatchRuntime {
    backend: Arc<dyn PlatformBackend>,
    policy: Arc<Mutex<PolicyEngine>>,
    leases: DesktopLeaseManager,
    kill_switch: KillSwitch,
    approval_gate: Arc<dyn ApprovalGate>,
    audit_logger: Option<AuditLogger>,
    visual_bus: Option<Arc<CuaVisualEventBus>>,
    frames: Mutex<FrameReferences>,
    ax_cache: Mutex<HashMap<(String, String), Vec<AxNode>>>,
    /// Optional per-thread active display preference `(display_id, isolate_ungranted_windows)`.
    active_displays: Mutex<HashMap<String, (String, bool)>>,
}

type BoundTargetKey = (Option<u32>, Option<String>, String);

impl BatchRuntime {
    #[must_use]
    pub fn new(
        backend: Arc<dyn PlatformBackend>,
        policy: PolicyEngine,
        leases: DesktopLeaseManager,
        kill_switch: KillSwitch,
        approval_gate: Arc<dyn ApprovalGate>,
        audit_logger: Option<AuditLogger>,
    ) -> Self {
        Self {
            backend,
            policy: Arc::new(Mutex::new(policy)),
            leases,
            kill_switch,
            approval_gate,
            audit_logger,
            visual_bus: None,
            frames: Mutex::default(),
            ax_cache: Mutex::default(),
            active_displays: Mutex::default(),
        }
    }

    /// Attaches an optional transient [`CuaVisualEventBus`] for synchronous, non-blocking ghost
    /// cursor and live preview telemetry.
    #[must_use]
    pub fn with_visual_bus(mut self, bus: Option<Arc<CuaVisualEventBus>>) -> Self {
        self.visual_bus = bus;
        self
    }

    /// Returns the attached transient [`CuaVisualEventBus`], if any.
    #[must_use]
    pub fn visual_bus(&self) -> Option<&Arc<CuaVisualEventBus>> {
        self.visual_bus.as_ref()
    }

    fn emit_visual(&self, event: CuaVisualEvent) {
        if let Some(bus) = &self.visual_bus {
            bus.emit(event);
        }
    }

    /// Hot-reloads `<profileDir>/computer-use.json` and enterprise `requirements.toml` while
    /// keeping existing per-session app grants intact.
    pub async fn reload_policy_from_disk(&self, profile_dir: &std::path::Path) {
        self.policy.lock().await.reload_from_disk(profile_dir);
    }

    /// Executes `request.actions` strictly sequentially, stopping on first failure/denial/kill-switch.
    pub async fn execute_batch(&self, request: BatchRequest) -> BatchExecutionReport {
        self.execute_batch_with_approval(request, self.approval_gate.as_ref())
            .await
    }

    pub async fn execute_batch_with_approval(
        &self,
        request: BatchRequest,
        gate: &dyn ApprovalGate,
    ) -> BatchExecutionReport {
        self.execute(request, false, gate).await
    }

    /// Observes a single window. AX can still succeed when that window cannot be captured.
    pub async fn execute_appshot(
        &self,
        thread_id: String,
        run_id: String,
        window_id: String,
    ) -> BatchExecutionReport {
        self.execute_appshot_with_approval(
            thread_id,
            run_id,
            window_id,
            self.approval_gate.as_ref(),
        )
        .await
    }

    /// Lists canonical app IDs granted for `thread_id` in the current session.
    pub async fn list_thread_grants(&self, thread_id: &str) -> Vec<String> {
        self.policy.lock().await.list_session_grants(thread_id)
    }

    /// Grants session-scoped access to `identity` for `thread_id`.
    pub async fn grant_app_for_thread(&self, thread_id: &str, identity: &AppIdentity) {
        self.policy
            .lock()
            .await
            .grant_for_thread(thread_id, identity);
    }

    /// Evaluates policy for `identity` in `thread_id`.
    pub async fn evaluate_app_for_thread(
        &self,
        thread_id: &str,
        identity: &AppIdentity,
    ) -> PolicyDecision {
        self.policy
            .lock()
            .await
            .evaluate_app_for_thread(thread_id, identity)
    }

    /// Sets or clears the thread's active display & ungranted-window isolation mode (`computer_switch_display`).
    pub async fn set_thread_display(
        &self,
        thread_id: &str,
        display_id: Option<String>,
        isolate_ungranted_windows: bool,
    ) {
        let mut map = self.active_displays.lock().await;
        match display_id {
            Some(id) if !id.trim().is_empty() => {
                map.insert(thread_id.to_owned(), (id, isolate_ungranted_windows));
            }
            _ => {
                map.remove(thread_id);
            }
        }
    }

    /// Reads the thread's active display preference `(display_id, isolate_ungranted_windows)`.
    pub async fn thread_display(&self, thread_id: &str) -> Option<(String, bool)> {
        self.active_displays.lock().await.get(thread_id).cloned()
    }

    /// Captures an Accessibility tree and computes an incremental diff against the thread's prior
    /// snapshot for the same window (unless `disable_diffing` is true or no prior snapshot exists).
    pub async fn ax_snapshot_diff(
        &self,
        thread_id: &str,
        window_id: Option<&str>,
        max_depth: u8,
        disable_diffing: bool,
    ) -> Result<AxTreeDiff, BackendError> {
        self.ax_snapshot_diff_inner(thread_id, window_id, max_depth, disable_diffing, true, true)
            .await
    }

    async fn ax_snapshot_diff_inner(
        &self,
        thread_id: &str,
        window_id: Option<&str>,
        max_depth: u8,
        disable_diffing: bool,
        update_baseline: bool,
        emit_target_bound: bool,
    ) -> Result<AxTreeDiff, BackendError> {
        if self.kill_switch.is_tripped() {
            return Err(BackendError::PermissionDenied(
                "已触发桌面急停开关，拒绝读取界面语义树".to_owned(),
            ));
        }
        if !self.policy.lock().await.requirements().allow_computer_use {
            return Err(BackendError::PermissionDenied(
                "管理员策略已全局禁用 Computer Use".to_owned(),
            ));
        }
        let windows = self.backend.list_windows().await?;
        let target_window = match window_id {
            Some(wid) => windows.iter().find(|w| w.window_id == wid),
            None => windows
                .iter()
                .find(|w| w.is_focused && w.onscreen && !w.is_minimized),
        };
        if let Some(win) = target_window {
            if win.is_sensitive_excluded {
                return Err(BackendError::PermissionDenied(
                    "目标窗口属于隐私排除目标，禁止读取界面语义树".to_owned(),
                ));
            }
            match self
                .policy
                .lock()
                .await
                .evaluate_app_for_thread(thread_id, &win.identity)
            {
                PolicyDecision::HardBlocked { reason } | PolicyDecision::Denied { reason } => {
                    return Err(BackendError::PermissionDenied(reason));
                }
                PolicyDecision::Allow | PolicyDecision::PromptUser { .. } => {}
            }
        } else {
            return Err(BackendError::NotFound(if window_id.is_some() {
                "指定的目标窗口不存在或已被排除，无法读取界面语义树".to_owned()
            } else {
                "当前没有可读取的前台窗口，无法读取界面语义树".to_owned()
            }));
        }
        if emit_target_bound && let Some(win) = target_window {
            self.emit_visual(CuaVisualEvent::TargetBound {
                thread_id: normalize_visual_thread_id(thread_id),
                pid: Some(win.pid),
                window_id: Some(win.window_id.clone()),
                app_name: win.app_name.clone(),
            });
        }
        let resolved_wid = target_window.map(|w| w.window_id.as_str()).or(window_id);
        let current = self.backend.ax_snapshot(resolved_wid, max_depth).await?;
        let key_wid = resolved_wid.unwrap_or("__active__");
        let key = (thread_id.to_owned(), key_wid.to_owned());
        let mut cache = self.ax_cache.lock().await;
        if cache.len() >= 64 && !cache.contains_key(&key) {
            cache.clear();
        }
        // Only diff against a prior snapshot whose element handles are still live in the backend;
        // if evicted, fall back cleanly to `"full"` so the caller never receives an empty diff
        // paired with stale IDs.
        let prev_live = cache.get(&key).filter(|prev| {
            prev.first()
                .is_none_or(|n| self.backend.ax_element_cache_contains(&n.id))
        });
        let diff = compute_ax_diff(
            prev_live.map(Vec::as_slice),
            &current,
            resolved_wid,
            disable_diffing,
        );
        if update_baseline {
            cache.insert(key, current);
        }
        Ok(diff)
    }

    /// Invalidates the cached AX snapshot for `(thread_id, window_id)` so the next observation is full.
    pub async fn clear_ax_cache(&self, thread_id: &str, window_id: Option<&str>) {
        let mut cache = self.ax_cache.lock().await;
        if let Some(wid) = window_id {
            cache.remove(&(thread_id.to_owned(), wid.to_owned()));
        } else {
            cache.retain(|(tid, _), _| tid != thread_id);
        }
    }

    pub async fn execute_appshot_with_approval(
        &self,
        thread_id: String,
        run_id: String,
        window_id: String,
        gate: &dyn ApprovalGate,
    ) -> BatchExecutionReport {
        let mut report = self
            .execute(
                BatchRequest {
                    title: "Appshot".to_owned(),
                    thread_id,
                    run_id,
                    desktop_target: "direct-host".to_owned(),
                    window_id: Some(window_id),
                    actions: vec![
                        ComputerAction::Screenshot { window_id: None },
                        ComputerAction::AxSnapshot {
                            window_id: None,
                            max_depth: 8,
                            disable_diffing: true,
                        },
                    ],
                    max_long_edge: DEFAULT_MAX_LONG_EDGE,
                    max_total_image_bytes: DEFAULT_MAX_IMAGE_BYTES,
                    return_state: ReturnStateMode::None,
                },
                true,
                gate,
            )
            .await;
        report.partial_observation = !report.steps[0].ok && report.steps[1].ok;
        report
    }

    async fn execute(
        &self,
        request: BatchRequest,
        appshot: bool,
        gate: &dyn ApprovalGate,
    ) -> BatchExecutionReport {
        const MAX_BATCH_ACTIONS: usize = 50;
        let total_actions = request.actions.len();
        if total_actions > MAX_BATCH_ACTIONS {
            return build_aborted_report(
                request.title,
                &request.actions,
                0,
                format!("单批桌面动作数 ({total_actions}) 超过上限 ({MAX_BATCH_ACTIONS})"),
                Vec::new(),
                true,
            );
        }
        // A native backend instance acts on one desktop. A caller-supplied label cannot
        // create an independent input lease for that same desktop.
        let lease = match self.leases.acquire_for_thread(
            "direct-host",
            normalize_visual_thread_id(&request.thread_id),
        ) {
            Ok(lease) => lease,
            Err(err) => {
                return build_aborted_report(
                    request.title,
                    &request.actions,
                    0,
                    err.to_string(),
                    Vec::new(),
                    false,
                );
            }
        };

        let mut steps = Vec::with_capacity(total_actions);
        let mut total_image_bytes: usize = 0;
        let mut first_error = None;
        let mut held_buttons: Vec<(crate::types::MouseButton, crate::types::TargetContext)> =
            Vec::new();
        let mut last_target_window_id: Option<String> = None;
        let mut last_emitted_target: Option<BoundTargetKey> = None;
        let mut any_mutating = false;

        for (index, action) in request.actions.iter().enumerate() {
            if gate.is_cancelled() {
                self.release_after_abort(&held_buttons).await;
                return build_aborted_report(
                    request.title,
                    &request.actions,
                    index,
                    "宿主运行已取消".into(),
                    steps,
                    true,
                );
            }
            if self.kill_switch.is_tripped() {
                let reason = format!(
                    "已触发急停开关（{:?}），终止剩余桌面操作",
                    self.kill_switch.snapshot().reason
                );
                self.release_after_abort(&held_buttons).await;
                drop(lease);
                return build_aborted_report(
                    request.title,
                    &request.actions,
                    index,
                    reason,
                    steps,
                    true,
                );
            }

            let step_result = self
                .execute_single_step(
                    index,
                    action,
                    &request,
                    appshot,
                    &mut total_image_bytes,
                    gate,
                    &mut held_buttons,
                    &mut last_target_window_id,
                    &mut last_emitted_target,
                )
                .await;

            match step_result {
                Ok(outcome) => {
                    steps.push(outcome);
                    if !action.is_read_only() {
                        any_mutating = true;
                        if index + 1 < total_actions {
                            tokio::time::sleep(std::time::Duration::from_millis(60)).await;
                        }
                    }
                }
                Err(StepFailure {
                    message: err_msg,
                    receipt,
                }) => {
                    first_error.get_or_insert_with(|| {
                        err_msg.lines().next().unwrap_or(&err_msg).to_owned()
                    });
                    steps.push(BatchStepOutcome {
                        index,
                        action_kind: action.kind_name().to_owned(),
                        ok: false,
                        skipped: false,
                        text: err_msg,
                        screenshot: None,
                        receipt,
                        capture_freshness: None,
                        capture_scope: None,
                        screenshot_id: None,
                    });
                    if appshot && index == 0 {
                        continue;
                    }
                    self.release_after_abort(&held_buttons).await;
                    for (rem_idx, rem_action) in request.actions.iter().enumerate().skip(index + 1)
                    {
                        steps.push(BatchStepOutcome {
                            index: rem_idx,
                            action_kind: rem_action.kind_name().to_owned(),
                            ok: false,
                            skipped: true,
                            text: NOT_EXECUTED_AFTER_FAILURE_MSG.to_owned(),
                            screenshot: None,
                            receipt: ActionReceipt::not_delivered(),
                            capture_freshness: None,
                            capture_scope: None,
                            screenshot_id: None,
                        });
                    }
                    drop(lease);
                    return summarize_report(request.title, total_actions, first_error, steps);
                }
            }
        }

        let post_state =
            if first_error.is_none() && !matches!(request.return_state, ReturnStateMode::None) {
                if gate.is_cancelled() {
                    first_error = Some("宿主运行已取消".to_owned());
                    None
                } else if self.kill_switch.is_tripped() {
                    first_error = Some("已触发桌面急停开关，终止状态读取".to_owned());
                    None
                } else {
                    if any_mutating {
                        tokio::time::sleep(std::time::Duration::from_millis(120)).await;
                    }
                    if gate.is_cancelled() {
                        first_error = Some("宿主运行已取消".to_owned());
                        None
                    } else if self.kill_switch.is_tripped() {
                        first_error = Some("已触发桌面急停开关，终止状态读取".to_owned());
                        None
                    } else {
                        let post_wid = request
                            .window_id
                            .as_deref()
                            .or(last_target_window_id.as_deref());
                        match self
                            .ax_snapshot_diff_inner(
                                &request.thread_id,
                                post_wid,
                                10,
                                matches!(request.return_state, ReturnStateMode::Full),
                                true,
                                false,
                            )
                            .await
                        {
                            Ok(diff) => Some(diff),
                            Err(BackendError::PermissionDenied(reason)) => {
                                first_error = Some(reason);
                                None
                            }
                            Err(_) => None,
                        }
                    }
                }
            } else {
                None
            };

        drop(lease);
        let mut report = summarize_report(request.title, total_actions, first_error, steps);
        report.post_state = post_state;
        report
    }

    async fn release_after_abort(
        &self,
        held_buttons: &[(crate::types::MouseButton, crate::types::TargetContext)],
    ) {
        for (button, target) in held_buttons.iter().rev() {
            let up = ComputerAction::MouseUp { button: *button };
            drop(
                self.backend
                    .execute_action(&up, target, self.kill_switch.synthetic_event_magic())
                    .await,
            );
        }
        self.backend.release_held_inputs().await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_single_step(
        &self,
        index: usize,
        action: &ComputerAction,
        request: &BatchRequest,
        appshot: bool,
        total_image_bytes: &mut usize,
        gate: &dyn ApprovalGate,
        held_buttons: &mut Vec<(crate::types::MouseButton, crate::types::TargetContext)>,
        last_target_window_id: &mut Option<String>,
        last_emitted_target: &mut Option<BoundTargetKey>,
    ) -> Result<BatchStepOutcome, StepFailure> {
        let original = action;
        if !self.policy.lock().await.requirements().allow_computer_use {
            return Err(StepFailure::blocked("管理员策略已全局禁用 Computer Use"));
        }
        if gate.is_plan_mode() && !action.is_read_only() {
            return Err(StepFailure::blocked(format!(
                "当前处于计划模式（Plan Mode），禁止执行桌面写入动作 `{}`",
                action.kind_name()
            )));
        }
        let mut window_id = request.window_id.as_deref();
        let mut resolved = None;
        let binding = if let ComputerAction::ClickImage {
            screenshot_id,
            coordinate,
            button,
            clicks,
            modifiers,
        } = action
        {
            let frames = self.frames.lock().await;
            let frame = match screenshot_id.as_deref().filter(|s| !s.trim().is_empty()) {
                Some(id) => frames.get(id, request),
                None => frames.latest_for_thread(request, window_id),
            }
            .ok_or_else(|| StepFailure::reobserve("截图引用已过期或不属于本次运行，请重新截图"))?;
            drop(frames);
            let point = frame
                .point(*coordinate)
                .ok_or_else(|| StepFailure::blocked("像素坐标超出了返回图像的边界"))?;
            resolved = Some(ComputerAction::Click {
                button: *button,
                coordinate: Some(point),
                clicks: *clicks,
                modifiers: modifiers.clone(),
            });
            Some(frame)
        } else {
            None
        };
        let action = resolved.as_ref().unwrap_or(original);
        if matches!(
            action,
            ComputerAction::MoveWindow { .. } | ComputerAction::ResizeWindow { .. }
        ) && window_id.is_none()
        {
            return Err(StepFailure::blocked("移动或缩放窗口需要显式 windowId"));
        }
        if let ComputerAction::ResizeWindow { width, height } = action
            && (*width == 0
                || *height == 0
                || *width > u32::from(u16::MAX)
                || *height > u32::from(u16::MAX))
        {
            return Err(StepFailure::blocked("窗口宽高须在 1–65535 之间"));
        }
        if let Some(frame) = &binding {
            if let Some(window) = &frame.context.window {
                if window_id.is_some_and(|id| id != window.window_id) {
                    return Err(StepFailure::blocked("截图与目标窗口不匹配"));
                }
                window_id = Some(&window.window_id);
            } else if window_id.is_none()
                && let Some(point) = action.target_coordinate()
                && let Some(hit_win) = frame.context.target_at(point)
            {
                window_id = Some(&hit_win.window_id);
            }
            self.validate_frame(frame, action.target_coordinate())
                .await?;
        }
        if let ComputerAction::HoldKey { duration_ms, .. } = action
            && *duration_ms > 10_000
        {
            return Err(StepFailure::blocked("HoldKey 持续时间不能超过 10000ms"));
        }
        // 0. Enforce hard-block rules on explicit OpenApp / FocusApp target names BEFORE dispatch.
        if let ComputerAction::OpenApp { app } | ComputerAction::FocusApp { app } = action
            && let Some(reason) = PolicyEngine::hard_block_app_query(app)
        {
            self.record_audit(
                request,
                action,
                RiskLevel::L3HighRisk,
                None,
                "blocked",
                None,
                false,
            );
            return Err(StepFailure::blocked(reason));
        }

        // 1. Live anti-race target inspection for mutating actions, plus fail-closed read-only window checks.
        let target_ctx = if action.is_read_only() {
            let scoped_wid = match action {
                ComputerAction::Screenshot { window_id: wid }
                | ComputerAction::AxSnapshot { window_id: wid, .. } => wid.as_deref().or(window_id),
                ComputerAction::Zoom { .. } => window_id,
                _ => None,
            };
            if let Some(wid) = scoped_wid {
                let windows = self
                    .backend
                    .list_windows()
                    .await
                    .map_err(|e| format!("无法枚举桌面窗口以校验安全策略：{e}"))?;
                let win = windows
                    .into_iter()
                    .find(|w| w.window_id == wid)
                    .ok_or_else(|| "指定的目标窗口不存在或已被排除".to_owned())?;
                crate::types::TargetContext {
                    app_identity: Some(win.identity.clone()),
                    window: Some(win),
                    window_scoped: true,
                    ..Default::default()
                }
            } else if matches!(action, ComputerAction::AxSnapshot { .. }) {
                let windows = self
                    .backend
                    .list_windows()
                    .await
                    .map_err(|e| format!("无法枚举桌面窗口以校验安全策略：{e}"))?;
                if let Some(win) = windows
                    .into_iter()
                    .find(|w| w.is_focused && w.onscreen && !w.is_minimized)
                {
                    crate::types::TargetContext {
                        app_identity: Some(win.identity.clone()),
                        window: Some(win),
                        window_scoped: false,
                        ..Default::default()
                    }
                } else {
                    Default::default()
                }
            } else {
                Default::default()
            }
        } else {
            self.backend
                .inspect_target(action, window_id)
                .await
                .map_err(|err| StepFailure::from_backend_error(err.before_delivery()))?
        };

        if target_ctx
            .window
            .as_ref()
            .is_some_and(|w| w.is_sensitive_excluded)
        {
            let identity = target_ctx.window.as_ref().map(|w| w.identity.clone());
            self.record_audit(
                request,
                action,
                RiskLevel::L3HighRisk,
                identity,
                "blocked",
                None,
                target_ctx.is_password_field,
            );
            return Err(StepFailure::blocked(
                "目标窗口属于隐私排除或安全硬阻断目标，拒绝操作",
            ));
        }

        if let Some(w) = &target_ctx.window {
            *last_target_window_id = Some(w.window_id.clone());
        }

        if let Some(reference) = &binding {
            let expected = target_ctx
                .coordinate
                .and_then(|point| reference.context.target_at(point));
            if !expected
                .zip(target_ctx.window.as_ref())
                .is_some_and(|(before, live)| {
                    before.same_window(live) && before.bounds == live.bounds
                })
            {
                return Err(StepFailure::reobserve(
                    "截图所示的点击目标已变化，请重新截图",
                ));
            }
        }

        let tier = self.backend.execution_tier();
        let (risk_level, app_decision, target_identity) = {
            let policy = self.policy.lock().await;
            let risk = policy.classify_action(action, &target_ctx, tier);
            let identity = target_ctx
                .window
                .as_ref()
                .map(|w| &w.identity)
                .or(target_ctx.app_identity.as_ref())
                .cloned();
            let decision = match &identity {
                Some(id) if !action.is_read_only() => {
                    policy.evaluate_app_for_thread(&request.thread_id, id)
                }
                Some(id) => match policy.evaluate_app_for_thread(&request.thread_id, id) {
                    PolicyDecision::HardBlocked { reason } => {
                        PolicyDecision::HardBlocked { reason }
                    }
                    PolicyDecision::Denied { reason } => PolicyDecision::Denied { reason },
                    PolicyDecision::Allow | PolicyDecision::PromptUser { .. } => {
                        PolicyDecision::Allow
                    }
                },
                None if !action.is_read_only() => PolicyDecision::Denied {
                    reason: "无法识别目标应用身份，拒绝执行桌面操作".to_owned(),
                },
                None => PolicyDecision::Allow,
            };
            (risk, decision, identity)
        };
        let waited_for_approval = matches!(app_decision, PolicyDecision::PromptUser { .. })
            || risk_level == RiskLevel::L3HighRisk;
        let mut pending_session_grant: Option<AppIdentity> = None;

        // 2. Enforce hard blocks, denies, first-use app prompt, and L3 mandatory HITL.
        match app_decision {
            PolicyDecision::HardBlocked { reason } | PolicyDecision::Denied { reason } => {
                self.record_audit(
                    request,
                    action,
                    risk_level,
                    target_identity,
                    "blocked",
                    None,
                    target_ctx.is_password_field,
                );
                return Err(StepFailure::blocked(reason));
            }
            PolicyDecision::PromptUser { can_persist } => {
                let app_key = target_identity.as_ref().map(AppIdentity::canonical_key);
                let app_label = target_ctx
                    .window
                    .as_ref()
                    .map(|w| w.app_name.as_str())
                    .filter(|s| !s.is_empty())
                    .or(app_key.as_deref())
                    .unwrap_or("目标应用");
                let prompt = ApprovalPrompt {
                    thread_id: request.thread_id.clone(),
                    run_id: request.run_id.clone(),
                    action_kind: action.kind_name().to_owned(),
                    risk_level,
                    app_identity: target_identity.clone(),
                    summary: format!("允许操控「{app_label}」执行 `{}`", action.kind_name()),
                    can_persist_app_grant: can_persist,
                };
                match gate
                    .request_approval(prompt)
                    .await
                    .map_err(StepFailure::blocked)?
                {
                    ApprovalOutcome::Deny => {
                        self.record_audit(
                            request,
                            action,
                            risk_level,
                            target_identity,
                            "denied_by_user",
                            None,
                            target_ctx.is_password_field,
                        );
                        return Err(StepFailure::blocked("用户拒绝了该应用的控制请求"));
                    }
                    ApprovalOutcome::AllowForSession => {
                        if can_persist
                            && let Some(id) = &target_identity
                            && id.can_persist_session_grant()
                        {
                            if gate.is_cancelled() {
                                return Err(StepFailure::blocked("宿主运行已取消"));
                            }
                            pending_session_grant = Some(id.clone());
                        }
                    }
                    ApprovalOutcome::AllowOnce => {}
                }
            }
            PolicyDecision::Allow => {}
        }

        if risk_level == RiskLevel::L3HighRisk {
            let prompt = ApprovalPrompt {
                thread_id: request.thread_id.clone(),
                run_id: request.run_id.clone(),
                action_kind: action.kind_name().to_owned(),
                risk_level,
                app_identity: target_identity.clone(),
                summary: target_ctx.confirmation_reason.clone().unwrap_or_else(|| {
                    format!("高危桌面操作 `{}` 需要人工确认", action.kind_name())
                }),
                can_persist_app_grant: false,
            };
            if gate
                .request_approval(prompt)
                .await
                .map_err(StepFailure::blocked)?
                == ApprovalOutcome::Deny
            {
                self.record_audit(
                    request,
                    action,
                    risk_level,
                    target_identity,
                    "l3_denied",
                    None,
                    target_ctx.is_password_field,
                );
                return Err(StepFailure::blocked("用户拒绝了高危桌面操作"));
            }
        }

        if waited_for_approval && !action.is_read_only() {
            let live = self
                .backend
                .inspect_target(action, window_id)
                .await
                .map_err(|err| StepFailure::from_backend_error(err.before_delivery()))?;
            if !target_ctx.same_target(&live) {
                self.record_audit(
                    request,
                    action,
                    risk_level,
                    target_identity,
                    "target_changed",
                    None,
                    target_ctx.is_password_field,
                );
                return Err(StepFailure::reobserve(
                    "等待确认期间目标已变化，请重新观察后再操作",
                ));
            }
        }
        if waited_for_approval && let Some(frame) = &binding {
            self.validate_frame(frame, action.target_coordinate())
                .await?;
        }
        if !action.is_read_only() && self.kill_switch.is_tripped() {
            self.record_audit(
                request,
                action,
                risk_level,
                target_identity,
                "stopped",
                None,
                target_ctx.is_password_field,
            );
            return Err(StepFailure::blocked("发送动作前已触发桌面急停"));
        }

        // Post-approval policy re-evaluation: ensure hot-reloaded deny/disable rules or plan-mode
        // switches that occurred while awaiting user confirmation are strictly enforced.
        if waited_for_approval {
            if gate.is_plan_mode() && !action.is_read_only() {
                return Err(StepFailure::blocked(
                    "等待确认期间已切换至计划模式，取消执行桌面写入动作",
                ));
            }
            let policy = self.policy.lock().await;
            if !policy.requirements().allow_computer_use {
                return Err(StepFailure::blocked(
                    "等待确认期间管理员策略已禁用 Computer Use",
                ));
            }
            if let Some(id) = &target_identity {
                match policy.evaluate_app_for_thread(&request.thread_id, id) {
                    PolicyDecision::HardBlocked { reason } | PolicyDecision::Denied { reason } => {
                        return Err(StepFailure::blocked(reason));
                    }
                    PolicyDecision::Allow | PolicyDecision::PromptUser { .. } => {}
                }
            }
            if !policy.requirements().allow_persistent_approval {
                pending_session_grant = None;
            }
        }

        // Persist session app grant ONLY after L3 approval, anti-race target checks, policy re-eval, and kill-switch pass.
        if let Some(id) = pending_session_grant {
            if gate.is_cancelled() {
                return Err(StepFailure::blocked("宿主运行已取消"));
            }
            self.policy
                .lock()
                .await
                .grant_for_thread(&request.thread_id, &id);
        }

        // 3. Execute action against OS backend.
        if gate.is_cancelled() {
            return Err(StepFailure::blocked("宿主运行已取消"));
        }
        self.emit_action_visual_events(
            &request.thread_id,
            action,
            &target_ctx,
            last_emitted_target,
        )
        .await;
        let mut screenshot_out: Option<EncodedScreenshot> = None;
        let mut capture_freshness = None;
        let mut capture_scope = None;
        let mut screenshot_id = None;
        let mut receipt = ActionReceipt::observation();
        let text = match action {
            ComputerAction::Wait { duration_ms } => {
                let capped = (*duration_ms).min(300_000);
                let mut remaining = capped;
                while remaining > 0 {
                    if gate.is_cancelled() {
                        return Err(StepFailure::blocked("宿主运行已取消"));
                    }
                    if self.kill_switch.is_tripped() {
                        return Err(StepFailure::blocked("等待期间已触发桌面急停"));
                    }
                    let slice = remaining.min(50);
                    tokio::time::sleep(Duration::from_millis(slice)).await;
                    remaining = remaining.saturating_sub(slice);
                }
                format!("waited {capped}ms")
            }
            ComputerAction::ListWindows => {
                let mut windows = self
                    .backend
                    .list_windows()
                    .await
                    .map_err(|e| e.to_string())?;
                let policy = self.policy.lock().await;
                for win in &mut windows {
                    let denied = win.is_sensitive_excluded
                        || matches!(
                            policy.evaluate_app_for_thread(&request.thread_id, &win.identity),
                            PolicyDecision::HardBlocked { .. } | PolicyDecision::Denied { .. }
                        );
                    if denied {
                        win.is_sensitive_excluded = true;
                        win.title = "[已隐藏安全窗口]".to_owned();
                        win.text_preview = None;
                    }
                }
                serde_json::to_string(&windows).map_err(|e| e.to_string())?
            }
            ComputerAction::AxSnapshot {
                window_id,
                max_depth,
                disable_diffing,
            } => {
                let effective_wid = window_id.as_deref().or(request.window_id.as_deref());
                // `computer_appshot` runs an auxiliary AX capture for preview metadata; do not
                // pollute the thread's incremental diff baseline so a subsequent `computer_ax_snapshot`
                // still returns a full actionable tree.
                let diff = self
                    .ax_snapshot_diff_inner(
                        &request.thread_id,
                        effective_wid,
                        *max_depth,
                        *disable_diffing,
                        !appshot,
                        false,
                    )
                    .await
                    .map_err(|err| StepFailure::from_backend_error(err.before_delivery()))?;
                serde_json::to_string(&diff).map_err(|e| e.to_string())?
            }
            ComputerAction::CursorPosition => {
                let [x, y] = self
                    .backend
                    .cursor_position()
                    .await
                    .map_err(|e| e.to_string())?;
                format!("X={x}, Y={y}")
            }
            ComputerAction::Screenshot { .. }
            | ComputerAction::DisplayScreenshot { .. }
            | ComputerAction::Zoom { .. } => {
                let window_id = match action {
                    ComputerAction::Screenshot { window_id } => {
                        window_id.as_deref().or(request.window_id.as_deref())
                    }
                    _ => request.window_id.as_deref(),
                };
                if matches!(action, ComputerAction::DisplayScreenshot { .. }) && window_id.is_some()
                {
                    return Err(StepFailure::blocked("显示器截图不能同时指定窗口"));
                }
                let consent = self.backend.screenshot_consent(window_id);
                if let Some(summary) = consent {
                    let prompt = ApprovalPrompt {
                        thread_id: request.thread_id.clone(),
                        run_id: request.run_id.clone(),
                        action_kind: action.kind_name().to_owned(),
                        risk_level: RiskLevel::L3HighRisk,
                        app_identity: None,
                        summary: summary.to_owned(),
                        can_persist_app_grant: false,
                    };
                    if gate
                        .request_approval(prompt)
                        .await
                        .map_err(StepFailure::blocked)?
                        == ApprovalOutcome::Deny
                    {
                        return Err(StepFailure::blocked("用户拒绝了 Wayland 截图请求"));
                    }
                    if gate.is_cancelled() {
                        return Err(StepFailure::blocked("宿主运行已取消"));
                    }
                    if self.kill_switch.is_tripped() {
                        return Err(StepFailure::blocked("申请截图前已触发桌面急停"));
                    }
                    if !self.policy.lock().await.requirements().allow_computer_use {
                        return Err(StepFailure::blocked(
                            "等待确认期间管理员策略已禁用 Computer Use",
                        ));
                    }
                }
                let before = if consent.is_none() {
                    FrameContext::observe(&*self.backend, window_id).await
                } else {
                    None
                };
                let active_display_pref = self.thread_display(&request.thread_id).await;
                let mut raw = match action {
                    ComputerAction::DisplayScreenshot { display_id } => {
                        self.backend.capture_display(display_id).await
                    }
                    ComputerAction::Zoom { .. } if window_id.is_none() => {
                        if let Some((display_id, _)) = &active_display_pref {
                            match self.backend.capture_display(display_id).await {
                                Ok(frame) => Ok(frame),
                                Err(_) => self.backend.capture_rgba(None).await,
                            }
                        } else {
                            self.backend.capture_rgba(None).await
                        }
                    }
                    ComputerAction::Zoom { .. } => self.backend.capture_rgba(window_id).await,
                    ComputerAction::Screenshot { .. } if window_id.is_none() => {
                        if let Some((display_id, _)) = &active_display_pref {
                            match self.backend.capture_display(display_id).await {
                                Ok(frame) => Ok(frame),
                                Err(_) => self.backend.capture_screenshot(None).await,
                            }
                        } else {
                            self.backend.capture_screenshot(None).await
                        }
                    }
                    _ => self.backend.capture_screenshot(window_id).await,
                }
                .map_err(|err| StepFailure::from_backend_error(err.before_delivery()))?;
                // Always redact HardBlocked / Denied / sensitive windows on display captures (fail-closed
                // if window listing fails), and additionally redact ungranted windows when isolation is enabled.
                if window_id.is_none() && raw.scope != CaptureScope::PortalSelection {
                    let windows = self
                        .backend
                        .list_windows()
                        .await
                        .map_err(|e| format!("截图安全涂黑枚举窗口失败：{e}"))?;
                    let isolate_ungranted = active_display_pref
                        .as_ref()
                        .is_some_and(|(_, isolate)| *isolate);
                    let policy = self.policy.lock().await;
                    let sx = if raw.display.logical_width > 0 {
                        f64::from(raw.width) / f64::from(raw.display.logical_width)
                    } else {
                        1.0
                    };
                    let sy = if raw.display.logical_height > 0 {
                        f64::from(raw.height) / f64::from(raw.display.logical_height)
                    } else {
                        1.0
                    };
                    for win in &windows {
                        if !win.onscreen || win.is_minimized {
                            continue;
                        }
                        let decision =
                            policy.evaluate_app_for_thread(&request.thread_id, &win.identity);
                        let must_redact = win.is_sensitive_excluded
                            || matches!(
                                decision,
                                PolicyDecision::HardBlocked { .. } | PolicyDecision::Denied { .. }
                            )
                            || (isolate_ungranted && decision != PolicyDecision::Allow);
                        if !must_redact {
                            continue;
                        }
                        let left = i64::from(win.bounds.x) - i64::from(raw.display.origin_x);
                        let top = i64::from(win.bounds.y) - i64::from(raw.display.origin_y);
                        let right = left + i64::from(win.bounds.width);
                        let bottom = top + i64::from(win.bounds.height);
                        let rx0 =
                            ((left as f64 * sx).floor() as i64).clamp(0, i64::from(raw.width));
                        let ry0 =
                            ((top as f64 * sy).floor() as i64).clamp(0, i64::from(raw.height));
                        let rx1 =
                            ((right as f64 * sx).ceil() as i64).clamp(0, i64::from(raw.width));
                        let ry1 =
                            ((bottom as f64 * sy).ceil() as i64).clamp(0, i64::from(raw.height));
                        if rx1 > rx0 && ry1 > ry0 {
                            raw.sensitive_rects.push(RectU32::new(
                                rx0 as u32,
                                ry0 as u32,
                                (rx1 - rx0) as u32,
                                (ry1 - ry0) as u32,
                            ));
                        }
                    }
                }
                // Best-effort AX password-field visual redaction WITHOUT disturbing the AX element cache.
                if raw.scope != CaptureScope::PortalSelection
                    && let Ok(password_rects) = self.backend.ax_password_rects(window_id).await
                {
                    let sx = if raw.display.logical_width > 0 {
                        f64::from(raw.width) / f64::from(raw.display.logical_width)
                    } else {
                        1.0
                    };
                    let sy = if raw.display.logical_height > 0 {
                        f64::from(raw.height) / f64::from(raw.display.logical_height)
                    } else {
                        1.0
                    };
                    for bounds in password_rects {
                        let left = i64::from(bounds.x) - i64::from(raw.display.origin_x);
                        let top = i64::from(bounds.y) - i64::from(raw.display.origin_y);
                        let right = left + i64::from(bounds.width);
                        let bottom = top + i64::from(bounds.height);
                        let rx0 =
                            ((left as f64 * sx).floor() as i64).clamp(0, i64::from(raw.width));
                        let ry0 =
                            ((top as f64 * sy).floor() as i64).clamp(0, i64::from(raw.height));
                        let rx1 =
                            ((right as f64 * sx).ceil() as i64).clamp(0, i64::from(raw.width));
                        let ry1 =
                            ((bottom as f64 * sy).ceil() as i64).clamp(0, i64::from(raw.height));
                        if rx1 > rx0 && ry1 > ry0 {
                            raw.sensitive_rects.push(RectU32::new(
                                rx0 as u32,
                                ry0 as u32,
                                (rx1 - rx0) as u32,
                                (ry1 - ry0) as u32,
                            ));
                        }
                    }
                }
                let context = if let Some(before) = before
                    && raw.scope != CaptureScope::PortalSelection
                {
                    let after = FrameContext::observe(&*self.backend, window_id).await;
                    if !after
                        .as_ref()
                        .is_some_and(|after| before.matches_for_capture(after))
                    {
                        return Err(StepFailure::reobserve(
                            "截图期间窗口或显示布局已变化，请重新截图",
                        ));
                    }
                    Some(before)
                } else {
                    None
                };
                capture_freshness = Some(raw.freshness);
                capture_scope = Some(raw.scope);
                redact_rectangles_rgba(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects)
                    .map_err(|e| e.to_string())?;
                let remaining = request
                    .max_total_image_bytes
                    .saturating_sub(*total_image_bytes)
                    .min(DEFAULT_MAX_IMAGE_BYTES);
                if remaining < 16 * 1024 {
                    return Err("本回合截图总字节预算已耗尽（上限 4 MiB）".to_owned().into());
                }
                let region = if let ComputerAction::Zoom { region } = action {
                    if let Some(prior) = self.frames.lock().await.latest(request, &raw.display.id) {
                        if !context
                            .as_ref()
                            .is_some_and(|c| prior.context.matches_for_capture(c))
                        {
                            return Err(StepFailure::reobserve("截图布局已变化，请重新截图"));
                        }
                        prior.crop(*region)
                    } else {
                        CaptureTransform::from_display(
                            &raw.display,
                            raw.width,
                            raw.height,
                            raw.width,
                            raw.height,
                        )
                        .zoom_region_to_capture_rect(*region)
                    }
                } else {
                    RectU32::new(0, 0, raw.width, raw.height)
                };
                let (pixels, width, height) = if matches!(action, ComputerAction::Zoom { .. }) {
                    crop_rgba(&raw.rgba, raw.width, raw.height, region)
                        .map_err(|e| e.to_string())?
                } else {
                    (raw.rgba, raw.width, raw.height)
                };
                let encoded = encode_screenshot_guarded(
                    &pixels,
                    width,
                    height,
                    request.max_long_edge,
                    remaining,
                )
                .map_err(|e| e.to_string())?;
                *total_image_bytes = total_image_bytes.saturating_add(encoded.bytes.len());
                let is_zoom = matches!(action, ComputerAction::Zoom { .. });
                if let Some(context) = context {
                    let reference = FrameReference::new(
                        request,
                        context,
                        &raw.display,
                        (raw.width, raw.height),
                        (encoded.width, encoded.height),
                        region,
                        is_zoom,
                    );
                    screenshot_id = Some(reference.id.clone());
                    self.frames.lock().await.insert(reference);
                }
                let summary = format!(
                    "captured {}x{} screenshot ({} bytes)",
                    encoded.width,
                    encoded.height,
                    encoded.bytes.len()
                );
                screenshot_out = Some(encoded);
                summary
            }
            _ => {
                let result = match self
                    .backend
                    .execute_action(
                        action,
                        &target_ctx,
                        self.kill_switch.synthetic_event_magic(),
                    )
                    .await
                {
                    Ok(res) => res,
                    Err(error) => {
                        let failed_receipt = error.failed_action_receipt();
                        let audit_outcome = if matches!(
                            failed_receipt.delivery,
                            crate::ActionDelivery::DeliveryUncertain
                        ) {
                            "delivery_uncertain"
                        } else {
                            "error"
                        };
                        self.record_audit(
                            request,
                            action,
                            risk_level,
                            target_identity,
                            audit_outcome,
                            None,
                            target_ctx.is_password_field,
                        );
                        return Err(StepFailure {
                            message: error.to_string(),
                            receipt: failed_receipt,
                        });
                    }
                };
                receipt = result.receipt;
                match action {
                    ComputerAction::MouseDown { button } => {
                        held_buttons.push((*button, target_ctx.clone()));
                    }
                    ComputerAction::MouseUp { button } => {
                        if let Some(pos) = held_buttons.iter().rposition(|(b, _)| b == button) {
                            held_buttons.remove(pos);
                        }
                    }
                    _ => {}
                }
                result.text
            }
        };

        self.record_audit(
            request,
            action,
            risk_level,
            target_identity,
            "ok",
            screenshot_out.as_ref().map(|s| s.sha256_hex.clone()),
            target_ctx.is_password_field,
        );

        Ok(BatchStepOutcome {
            index,
            action_kind: original.kind_name().to_owned(),
            ok: true,
            skipped: false,
            text,
            screenshot: screenshot_out,
            receipt,
            capture_freshness,
            capture_scope,
            screenshot_id,
        })
    }

    async fn resolve_ax_visual_target(
        &self,
        thread_id: &str,
        window_id: Option<&str>,
        element_id: &str,
    ) -> Option<AxNode> {
        self.visual_bus.as_ref()?;
        let ids = [element_id.to_owned()];
        if let Ok(mut nodes) = self.backend.resolve_ax_elements(window_id, &ids).await
            && let Some(node) = nodes.pop()
        {
            return Some(node);
        }
        let cache = self.ax_cache.lock().await;
        if let Some(wid) = window_id
            && let Some(nodes) = cache.get(&(thread_id.to_owned(), wid.to_owned()))
            && let Some(node) = nodes.iter().find(|n| n.id == element_id)
        {
            return Some(node.clone());
        }
        cache
            .iter()
            .filter(|((tid, _), _)| tid == thread_id)
            .find_map(|(_, nodes)| nodes.iter().find(|n| n.id == element_id).cloned())
    }

    fn emit_target_bound_if_changed(
        &self,
        thread_id: &str,
        pid: Option<u32>,
        window_id: Option<String>,
        app_name: String,
        last_emitted_target: &mut Option<BoundTargetKey>,
    ) {
        let key = (pid, window_id.clone(), app_name.clone());
        if last_emitted_target.as_ref() == Some(&key) {
            return;
        }
        *last_emitted_target = Some(key);
        self.emit_visual(CuaVisualEvent::TargetBound {
            thread_id: thread_id.to_owned(),
            pid,
            window_id,
            app_name,
        });
    }

    async fn emit_action_visual_events(
        &self,
        raw_thread_id: &str,
        action: &ComputerAction,
        target_ctx: &TargetContext,
        last_emitted_target: &mut Option<BoundTargetKey>,
    ) {
        if self.visual_bus.is_none() {
            return;
        }
        let thread_id = normalize_visual_thread_id(raw_thread_id);
        if let Some(win) = &target_ctx.window {
            self.emit_target_bound_if_changed(
                &thread_id,
                Some(win.pid),
                Some(win.window_id.clone()),
                win.app_name.clone(),
                last_emitted_target,
            );
        }

        let target_window_id = target_ctx.window.as_ref().map(|w| w.window_id.as_str());
        let ax_node = match action.element_id() {
            Some(element_id) => {
                self.resolve_ax_visual_target(raw_thread_id, target_window_id, element_id)
                    .await
            }
            None => None,
        };
        let ax_center = ax_node
            .as_ref()
            .and_then(|node| node.bounds)
            .filter(|b| b.width > 0 && b.height > 0)
            .map(|b| {
                let [cx, cy] = b.center();
                (cx as f32, cy as f32)
            });
        let ax_label = ax_node
            .as_ref()
            .and_then(|node| node.name.as_deref())
            .and_then(concise_text_snippet);
        let key_coord = target_ctx.coordinate.map(|[cx, cy]| (cx as f32, cy as f32));

        match action {
            ComputerAction::MouseMove { coordinate: [x, y] } => {
                self.emit_visual(CuaVisualEvent::PointerMove {
                    thread_id,
                    x: *x as f32,
                    y: *y as f32,
                    action_title: Some("移动光标".to_owned()),
                });
            }
            ComputerAction::Click {
                button,
                coordinate,
                clicks,
                ..
            } => {
                if let Some([x, y]) = coordinate.or(target_ctx.coordinate) {
                    let title = match button {
                        MouseButton::Right => "右键点击",
                        MouseButton::Middle => "中键点击",
                        MouseButton::Left => {
                            if *clicks >= 3 {
                                "三击坐标"
                            } else if *clicks == 2 {
                                "双击坐标"
                            } else {
                                "点击坐标"
                            }
                        }
                    };
                    self.emit_visual(CuaVisualEvent::PointerClick {
                        thread_id,
                        x: x as f32,
                        y: y as f32,
                        double_click: *clicks >= 2,
                        action_title: Some(title.to_owned()),
                    });
                }
            }
            ComputerAction::MouseDown { button } => {
                if let Some([x, y]) = target_ctx.coordinate {
                    let title = match button {
                        MouseButton::Right => "按下右键",
                        MouseButton::Middle => "按下中键",
                        MouseButton::Left => "按下鼠标",
                    };
                    self.emit_visual(CuaVisualEvent::PointerClick {
                        thread_id,
                        x: x as f32,
                        y: y as f32,
                        double_click: false,
                        action_title: Some(title.to_owned()),
                    });
                }
            }
            ComputerAction::MouseUp { .. } => {
                if let Some([x, y]) = target_ctx.coordinate {
                    self.emit_visual(CuaVisualEvent::PointerMove {
                        thread_id,
                        x: x as f32,
                        y: y as f32,
                        action_title: Some("松开鼠标".to_owned()),
                    });
                }
            }
            ComputerAction::Drag {
                start: [sx, sy],
                end: [ex, ey],
                ..
            } => {
                self.emit_visual(CuaVisualEvent::PointerDrag {
                    thread_id,
                    from: (*sx as f32, *sy as f32),
                    to: (*ex as f32, *ey as f32),
                    action_title: Some("拖拽".to_owned()),
                });
            }
            ComputerAction::Scroll {
                direction,
                coordinate,
                ..
            } => {
                let point = coordinate.or(target_ctx.coordinate).or_else(|| {
                    target_ctx
                        .window
                        .as_ref()
                        .filter(|w| w.bounds.width > 0 && w.bounds.height > 0)
                        .map(|w| w.bounds.center())
                });
                if let Some([x, y]) = point {
                    let title = match direction {
                        ScrollDirection::Up => "向上滚动",
                        ScrollDirection::Down => "向下滚动",
                        ScrollDirection::Left => "向左滚动",
                        ScrollDirection::Right => "向右滚动",
                    };
                    self.emit_visual(CuaVisualEvent::PointerScroll {
                        thread_id,
                        x: x as f32,
                        y: y as f32,
                        action_title: Some(title.to_owned()),
                    });
                }
            }
            ComputerAction::Type { text } => {
                let title = if target_ctx.is_password_field {
                    "输入文本".to_owned()
                } else if let Some(snippet) = concise_text_snippet(text) {
                    format!("输入「{snippet}」")
                } else {
                    "输入文本".to_owned()
                };
                self.emit_visual(CuaVisualEvent::KeyAction {
                    thread_id,
                    x: key_coord.map(|p| p.0),
                    y: key_coord.map(|p| p.1),
                    action_title: Some(title),
                });
            }
            ComputerAction::Paste { .. } => {
                self.emit_visual(CuaVisualEvent::KeyAction {
                    thread_id,
                    x: key_coord.map(|p| p.0),
                    y: key_coord.map(|p| p.1),
                    action_title: Some("粘贴文本".to_owned()),
                });
            }
            ComputerAction::Key { combo, .. } | ComputerAction::HoldKey { combo, .. } => {
                let title = if target_ctx.is_password_field {
                    "按键".to_owned()
                } else {
                    let pretty = format_key_combo_badge(combo);
                    if pretty.is_empty() {
                        "按键".to_owned()
                    } else {
                        format!("按键 {pretty}")
                    }
                };
                self.emit_visual(CuaVisualEvent::KeyAction {
                    thread_id,
                    x: key_coord.map(|p| p.0),
                    y: key_coord.map(|p| p.1),
                    action_title: Some(title),
                });
            }
            ComputerAction::AxPress { .. }
            | ComputerAction::AxPerformAction { .. }
            | ComputerAction::AxSetChecked { .. }
            | ComputerAction::AxSetExpanded { .. } => {
                let title = match action {
                    ComputerAction::AxPress { .. } => ax_label
                        .as_deref()
                        .map_or_else(|| "点击控件".to_owned(), |l| format!("点击「{l}」")),
                    ComputerAction::AxPerformAction { ax_action, .. } => ax_label
                        .as_deref()
                        .map_or_else(|| format!("执行 {ax_action}"), |l| format!("操作「{l}」")),
                    ComputerAction::AxSetChecked { checked: true, .. } => ax_label
                        .as_deref()
                        .map_or_else(|| "勾选选项".to_owned(), |l| format!("勾选「{l}」")),
                    ComputerAction::AxSetChecked { checked: false, .. } => ax_label
                        .as_deref()
                        .map_or_else(|| "取消勾选".to_owned(), |l| format!("取消勾选「{l}」")),
                    ComputerAction::AxSetExpanded { expanded: true, .. } => ax_label
                        .as_deref()
                        .map_or_else(|| "展开控件".to_owned(), |l| format!("展开「{l}」")),
                    ComputerAction::AxSetExpanded {
                        expanded: false, ..
                    } => ax_label
                        .as_deref()
                        .map_or_else(|| "收起控件".to_owned(), |l| format!("收起「{l}」")),
                    _ => unreachable!(),
                };
                if let Some((x, y)) = ax_center {
                    self.emit_visual(CuaVisualEvent::PointerClick {
                        thread_id,
                        x,
                        y,
                        double_click: false,
                        action_title: Some(title),
                    });
                } else {
                    self.emit_visual(CuaVisualEvent::KeyAction {
                        thread_id,
                        x: None,
                        y: None,
                        action_title: Some(title),
                    });
                }
            }
            ComputerAction::AxSetValue { value, .. } => {
                let is_password =
                    target_ctx.is_password_field || ax_node.as_ref().is_some_and(|n| n.is_password);
                let title = if is_password {
                    "输入文本".to_owned()
                } else if let Some(label) = ax_label.as_deref() {
                    format!("输入「{label}」")
                } else if let Some(snippet) = concise_text_snippet(value) {
                    format!("输入「{snippet}」")
                } else {
                    "输入文本".to_owned()
                };
                self.emit_visual(CuaVisualEvent::KeyAction {
                    thread_id,
                    x: ax_center.map(|p| p.0),
                    y: ax_center.map(|p| p.1),
                    action_title: Some(title),
                });
            }
            ComputerAction::AxSelectText { .. } => {
                let title = ax_label
                    .as_deref()
                    .map_or_else(|| "选中文本".to_owned(), |l| format!("选中「{l}」文本"));
                self.emit_visual(CuaVisualEvent::KeyAction {
                    thread_id,
                    x: ax_center.map(|p| p.0),
                    y: ax_center.map(|p| p.1),
                    action_title: Some(title),
                });
            }
            ComputerAction::Screenshot { .. }
            | ComputerAction::DisplayScreenshot { .. }
            | ComputerAction::ClickImage { .. }
            | ComputerAction::Zoom { .. }
            | ComputerAction::ListWindows
            | ComputerAction::AxSnapshot { .. }
            | ComputerAction::MoveWindow { .. }
            | ComputerAction::ResizeWindow { .. }
            | ComputerAction::CursorPosition
            | ComputerAction::OpenApp { .. }
            | ComputerAction::FocusApp { .. }
            | ComputerAction::Wait { .. } => {}
        }
    }

    async fn validate_frame(
        &self,
        frame: &FrameReference,
        point: Option<[i32; 2]>,
    ) -> Result<(), StepFailure> {
        let window = frame.context.window.as_ref().map(|w| w.window_id.as_str());
        let live = FrameContext::observe(&*self.backend, window).await;
        if live.as_ref().is_some_and(|context| {
            frame.context.matches(context)
                && point.is_none_or(|pt| frame.context.point_unoccluded_for(context, pt))
        }) {
            Ok(())
        } else {
            Err(StepFailure::reobserve(
                "截图对应的进程、窗口或显示布局已变化，请重新截图",
            ))
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_audit(
        &self,
        request: &BatchRequest,
        action: &ComputerAction,
        risk_level: RiskLevel,
        app_identity: Option<AppIdentity>,
        outcome: &str,
        screenshot_sha256: Option<String>,
        is_password_field: bool,
    ) {
        let Some(logger) = &self.audit_logger else {
            return;
        };
        let sanitized_summary = match action {
            ComputerAction::Type { .. }
            | ComputerAction::Paste { .. }
            | ComputerAction::AxSetValue { .. }
                if is_password_field =>
            {
                Some("[REDACTED]".to_owned())
            }
            _ => Some(action.kind_name().to_owned()),
        };
        if let Err(err) = logger.append(AuditEntry {
            timestamp_ms: 0,
            thread_id: request.thread_id.clone(),
            run_id: request.run_id.clone(),
            action_kind: action.kind_name().to_owned(),
            risk_level,
            app_identity,
            sanitized_summary,
            outcome: outcome.to_owned(),
            screenshot_sha256,
        }) {
            tracing::warn!(%err, "failed to append computer-use audit log entry");
        }
    }
}

fn concise_text_snippet(raw: &str) -> Option<String> {
    const MAX_SNIPPET_CHARS: usize = 12;
    let mut out = String::new();
    let mut count = 0usize;
    let mut pending_space = false;
    let mut truncated = false;

    for ch in raw.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if count > 0 {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            if count >= MAX_SNIPPET_CHARS {
                truncated = true;
                break;
            }
            out.push(' ');
            count += 1;
            pending_space = false;
        }
        if count >= MAX_SNIPPET_CHARS {
            truncated = true;
            break;
        }
        out.push(ch);
        count += 1;
    }

    if out.is_empty() {
        return None;
    }
    let trimmed = out.trim_end();
    if truncated {
        Some(format!("{trimmed}…"))
    } else {
        Some(trimmed.to_owned())
    }
}

fn format_key_combo_badge(combo: &str) -> String {
    let trimmed = combo.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Preserve literal `+` keys (e.g. `"+"` -> `"+"`, `"cmd++"` -> `"⌘+"`, `"cmd+shift++"` -> `"⌘⇧+"`).
    let mut tokens: Vec<&str> = Vec::new();
    let mut rest = trimmed;
    while !rest.is_empty() {
        if rest == "+" {
            tokens.push("+");
            break;
        }
        if let Some(pos) = rest.find('+') {
            let head = rest[..pos].trim();
            let after = rest[pos + 1..].trim_start();
            if !head.is_empty() {
                tokens.push(head);
            }
            if after == "+" {
                tokens.push("+");
                break;
            }
            rest = after;
        } else {
            let tail = rest.trim();
            if !tail.is_empty() {
                tokens.push(tail);
            }
            break;
        }
    }

    let mut mods = String::new();
    let mut keys: Vec<String> = Vec::new();
    for part in tokens {
        match part.to_ascii_lowercase().as_str() {
            "cmd" | "command" | "meta" | "super" | "win" => mods.push('⌘'),
            "ctrl" | "control" => mods.push('⌃'),
            "alt" | "option" | "opt" => mods.push('⌥'),
            "shift" => mods.push('⇧'),
            _ => {
                let mut chars = part.chars();
                if let (Some(ch), None) = (chars.next(), chars.next())
                    && ch.is_ascii_alphabetic()
                {
                    keys.push(ch.to_ascii_uppercase().to_string());
                } else {
                    keys.push(part.to_owned());
                }
            }
        }
    }
    if mods.is_empty() {
        keys.join("+")
    } else if keys.is_empty() {
        mods
    } else {
        format!("{mods}{}", keys.join("+"))
    }
}

fn build_aborted_report(
    title: String,
    actions: &[ComputerAction],
    fail_index: usize,
    reason: String,
    mut steps: Vec<BatchStepOutcome>,
    blocked: bool,
) -> BatchExecutionReport {
    const MAX_BACKFILL_STEPS: usize = 50;
    let first_line = reason.lines().next().unwrap_or(&reason).to_owned();
    let end = actions
        .len()
        .min(fail_index.saturating_add(MAX_BACKFILL_STEPS));
    for (idx, action) in actions[..end].iter().enumerate().skip(fail_index) {
        let is_trigger = idx == fail_index;
        steps.push(BatchStepOutcome {
            index: idx,
            action_kind: action.kind_name().to_owned(),
            ok: false,
            skipped: !is_trigger,
            text: if is_trigger {
                reason.clone()
            } else {
                NOT_EXECUTED_AFTER_FAILURE_MSG.to_owned()
            },
            screenshot: None,
            receipt: if is_trigger && action.is_read_only() {
                ActionReceipt::observation()
            } else if is_trigger && blocked {
                ActionReceipt::blocked()
            } else {
                ActionReceipt::not_delivered()
            },
            capture_freshness: None,
            capture_scope: None,
            screenshot_id: None,
        });
    }
    summarize_report(title, actions.len(), Some(first_line), steps)
}

fn summarize_report(
    title: String,
    total_actions: usize,
    first_error_line: Option<String>,
    steps: Vec<BatchStepOutcome>,
) -> BatchExecutionReport {
    let succeeded_actions = steps.iter().filter(|s| s.ok).count();
    let skipped_actions = steps.iter().filter(|s| s.skipped).count();
    let failed_actions = steps.iter().filter(|s| !s.ok && !s.skipped).count();
    BatchExecutionReport {
        title,
        total_actions,
        succeeded_actions,
        failed_actions,
        skipped_actions,
        first_error_line,
        partial_observation: false,
        steps,
        post_state: None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::backend::{BackendError, RawCaptureFrame};
    use crate::geometry::{DisplayInfo, RectI32};
    use crate::policy::{AllowDeny, ComputerUseConfig, ComputerUseRequirements};
    use crate::types::{
        AxNode, ExecutionTier, MouseButton, PermissionState, PermissionStatus, TargetContext,
        WindowInfo,
    };

    struct MockBackend {
        target_app: AppIdentity,
        target_pid: AtomicUsize,
        executed: AtomicUsize,
    }

    impl PlatformBackend for MockBackend {
        fn execution_tier(&self) -> ExecutionTier {
            ExecutionTier::DirectHost
        }
        fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
            Box::pin(async {
                Ok(PermissionStatus {
                    os: "macos".to_owned(),
                    screen_capture: PermissionState::Granted,
                    accessibility: PermissionState::Granted,
                    input_injection: PermissionState::Granted,
                    input_monitoring: PermissionState::Granted,
                    recommended_tier: ExecutionTier::DirectHost,
                    guidance: Vec::new(),
                })
            })
        }
        fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
            let id = self.target_app.clone();
            let pid = self.target_pid.load(Ordering::SeqCst) as u32;
            Box::pin(async move {
                Ok(vec![WindowInfo {
                    window_id: "w1".to_owned(),
                    pid,
                    title: "Notes".to_owned(),
                    app_name: "Notes".to_owned(),
                    identity: id,
                    bounds: RectI32::new(0, 0, 800, 600),
                    is_focused: true,
                    is_minimized: false,
                    is_sensitive_excluded: false,
                    subrole: Some("AXStandardWindow".to_owned()),
                    text_preview: None,
                    is_main: true,
                    onscreen: true,
                }])
            })
        }
        fn inspect_target<'a>(
            &'a self,
            action: &'a ComputerAction,
            _window_id: Option<&'a str>,
        ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
            let id = self.target_app.clone();
            let pid = self.target_pid.load(Ordering::SeqCst) as u32;
            Box::pin(async move {
                if matches!(action, ComputerAction::OpenApp { .. }) {
                    return Ok(TargetContext {
                        app_identity: Some(id),
                        ..Default::default()
                    });
                }
                Ok(TargetContext {
                    window: Some(WindowInfo {
                        window_id: "w1".to_owned(),
                        pid,
                        title: "Notes".to_owned(),
                        app_name: "Notes".to_owned(),
                        identity: id,
                        bounds: RectI32::new(0, 0, 800, 600),
                        is_focused: true,
                        is_minimized: false,
                        is_sensitive_excluded: false,
                        subrole: Some("AXStandardWindow".to_owned()),
                        text_preview: None,
                        is_main: true,
                        onscreen: true,
                    }),
                    ..Default::default()
                })
            })
        }
        fn capture_rgba(
            &self,
            _window_id: Option<&str>,
        ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
            Box::pin(async {
                Ok(RawCaptureFrame {
                    width: 64,
                    height: 64,
                    rgba: vec![120u8; 64 * 64 * 4],
                    freshness: CaptureFreshness::Unverified,
                    scope: CaptureScope::Display,
                    display: DisplayInfo {
                        id: "d1".to_owned(),
                        name: "Main".to_owned(),
                        origin_x: 0,
                        origin_y: 0,
                        logical_width: 64,
                        logical_height: 64,
                        physical_width: 64,
                        physical_height: 64,
                        scale_factor: 1.0,
                        is_primary: true,
                    },
                    sensitive_rects: Vec::new(),
                })
            })
        }
        fn ax_snapshot(
            &self,
            _window_id: Option<&str>,
            _max_depth: u8,
        ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
            Box::pin(async { Ok([10, 20]) })
        }
        fn execute_action<'a>(
            &'a self,
            action: &'a ComputerAction,
            _target: &'a TargetContext,
            _magic: u64,
        ) -> BoxFuture<'a, Result<crate::ActionExecution, BackendError>> {
            self.executed.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                match action {
                    ComputerAction::AxPress { element_id } if element_id == "timed-out" => Err(
                        BackendError::Execution("provider timed out after dispatch".to_owned()),
                    ),
                    ComputerAction::AxSetValue { .. } => Ok(crate::ActionExecution::verified(
                        "observed requested value",
                        crate::ActionVerification::ValueReadBack,
                    )),
                    _ => Ok(crate::ActionExecution::submitted(format!(
                        "executed {}",
                        action.kind_name()
                    ))),
                }
            })
        }
    }

    struct FixedApproval(ApprovalOutcome, AtomicUsize);
    impl ApprovalGate for FixedApproval {
        fn request_approval<'a>(
            &'a self,
            _prompt: ApprovalPrompt,
        ) -> BoxFuture<'a, Result<ApprovalOutcome, String>> {
            self.1.fetch_add(1, Ordering::SeqCst);
            let out = self.0;
            Box::pin(async move { Ok(out) })
        }
    }

    struct ReplacingApproval(Arc<MockBackend>);

    impl ApprovalGate for ReplacingApproval {
        fn request_approval<'a>(
            &'a self,
            _prompt: ApprovalPrompt,
        ) -> BoxFuture<'a, Result<ApprovalOutcome, String>> {
            Box::pin(async {
                self.0.target_pid.store(200, Ordering::SeqCst);
                Ok(ApprovalOutcome::AllowOnce)
            })
        }
    }

    #[tokio::test]
    async fn an_approval_cannot_be_used_on_a_replaced_window() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(ReplacingApproval(backend.clone())),
            None,
        );
        let report = runtime
            .execute_batch(BatchRequest {
                title: "bound window".to_owned(),
                thread_id: "thread".to_owned(),
                run_id: "run".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![ComputerAction::AxPress {
                    element_id: "observed".to_owned(),
                }],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(report.failed_actions, 1);
        assert!(report.first_error_line.unwrap().contains("目标已变化"));
        assert_eq!(backend.executed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn app_policy_applies_to_background_launch_without_a_window() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "org.example.denied".into(),
                team_id: None,
                code_signed: false,
            },
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let mut config = ComputerUseConfig::default();
        config
            .macos
            .bundle_ids
            .insert("org.example.denied".into(), AllowDeny::Deny);
        let gate = Arc::new(FixedApproval(
            ApprovalOutcome::AllowOnce,
            AtomicUsize::new(0),
        ));
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(ComputerUseRequirements::default(), config),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            gate.clone(),
            None,
        );
        let result = runtime
            .execute_batch(BatchRequest {
                title: "background launch".into(),
                thread_id: "thread".into(),
                run_id: "run".into(),
                desktop_target: "direct-host".into(),
                window_id: None,
                actions: vec![ComputerAction::OpenApp {
                    app: "App from inventory".into(),
                }],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(result.failed_actions, 1);
        assert_eq!(
            result.steps[0].receipt.delivery,
            crate::ActionDelivery::NotDelivered
        );
        assert_eq!(gate.1.load(Ordering::SeqCst), 0);
        assert_eq!(backend.executed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn batch_stops_on_hard_blocked_terminal_and_backfills_remaining_steps() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Terminal".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let gate = Arc::new(FixedApproval(
            ApprovalOutcome::AllowForSession,
            AtomicUsize::new(0),
        ));
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            gate,
            None,
        );

        let report = runtime
            .execute_batch(BatchRequest {
                title: "Click terminal".to_owned(),
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: None,
                actions: vec![
                    ComputerAction::Screenshot { window_id: None },
                    ComputerAction::Click {
                        button: MouseButton::Left,
                        coordinate: Some([10, 10]),
                        clicks: 1,
                        modifiers: Vec::new(),
                    },
                    ComputerAction::Type {
                        text: "rm -rf /".to_owned(),
                    },
                ],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(report.succeeded_actions, 1);
        assert_eq!(report.failed_actions, 1);
        assert_eq!(report.skipped_actions, 1);
        assert_eq!(
            report.steps[0].receipt.delivery,
            crate::ActionDelivery::NotApplicable
        );
        assert_eq!(
            report.steps[1].receipt.delivery,
            crate::ActionDelivery::NotDelivered
        );
        assert_eq!(
            report.steps[2].receipt.delivery,
            crate::ActionDelivery::NotDelivered
        );
        assert_eq!(report.steps[2].text, NOT_EXECUTED_AFTER_FAILURE_MSG);
        assert_eq!(backend.executed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn receipts_preserve_verification_and_stop_after_uncertain_delivery() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowOnce,
                AtomicUsize::new(0),
            )),
            None,
        );
        let report = runtime
            .execute_batch(BatchRequest {
                title: "Check delivery evidence".to_owned(),
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: None,
                actions: vec![
                    ComputerAction::AxPress {
                        element_id: "button".to_owned(),
                    },
                    ComputerAction::AxSetValue {
                        element_id: "entry".to_owned(),
                        value: "example".to_owned(),
                    },
                    ComputerAction::AxPress {
                        element_id: "timed-out".to_owned(),
                    },
                    ComputerAction::AxPress {
                        element_id: "another-button".to_owned(),
                    },
                ],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(
            report.steps[0].receipt.delivery,
            crate::ActionDelivery::DeliveredUnverified
        );
        assert_eq!(
            report.steps[0].receipt.retry,
            crate::ActionRetry::ObserveFirst
        );
        assert_eq!(
            report.steps[1].receipt.verification,
            Some(crate::ActionVerification::ValueReadBack)
        );
        assert_eq!(report.steps[1].receipt.retry, crate::ActionRetry::NotNeeded);
        assert_eq!(
            report.steps[2].receipt.delivery,
            crate::ActionDelivery::DeliveryUncertain
        );
        assert_eq!(
            report.steps[2].receipt.retry,
            crate::ActionRetry::ObserveFirst
        );
        assert!(report.steps[3].skipped);
        assert_eq!(
            report.steps[3].receipt.delivery,
            crate::ActionDelivery::NotDelivered
        );
        assert_eq!(backend.executed.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn l3_shortcut_triggers_approval_even_when_app_is_allowlisted() {
        let app = AppIdentity::MacOs {
            bundle_id: "com.apple.Notes".to_owned(),
            team_id: None,
            code_signed: true,
        };
        let mut cfg = ComputerUseConfig::default();
        cfg.macos
            .bundle_ids
            .insert("com.apple.Notes".to_owned(), AllowDeny::Allow);

        let backend = Arc::new(MockBackend {
            target_app: app,
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let gate = Arc::new(FixedApproval(ApprovalOutcome::Deny, AtomicUsize::new(0)));
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(ComputerUseRequirements::default(), cfg),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            gate.clone(),
            None,
        );

        let report = runtime
            .execute_batch(BatchRequest {
                title: "Quit Notes".to_owned(),
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: None,
                actions: vec![ComputerAction::Key {
                    combo: "Cmd+Q".to_owned(),
                    repeat: 1,
                }],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(gate.1.load(Ordering::SeqCst), 1);
        assert_eq!(report.failed_actions, 1);
        assert_eq!(backend.executed.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn kill_switch_halts_batch_immediately() {
        let app = AppIdentity::MacOs {
            bundle_id: "com.apple.Notes".to_owned(),
            team_id: None,
            code_signed: true,
        };
        let ks = KillSwitch::new("Ctrl+Shift+Esc");
        ks.observe_os_input(0, false); // Simulated user hardware mouse movement.

        let backend = Arc::new(MockBackend {
            target_app: app,
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let gate = Arc::new(FixedApproval(
            ApprovalOutcome::AllowOnce,
            AtomicUsize::new(0),
        ));
        let runtime = BatchRuntime::new(
            backend.clone(),
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            ks,
            gate,
            None,
        );

        let report = runtime
            .execute_batch(BatchRequest {
                title: "Aborted".to_owned(),
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: None,
                actions: vec![ComputerAction::Screenshot { window_id: None }],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(report.failed_actions, 1);
        assert!(report.first_error_line.unwrap().contains("急停"));
    }

    #[test]
    fn text_selection_range_disambiguates_prefix_and_suffix() {
        use crate::types::{TextSelectionType, resolve_text_selection_range};

        let hay = "hello world, hello again, hello end";
        let (loc, len) = resolve_text_selection_range(
            hay,
            "hello",
            Some("world, "),
            Some(" again"),
            TextSelectionType::Text,
        )
        .expect("disambiguated match");
        assert_eq!((loc, len), (13, 5));

        let (c_before, c_before_len) = resolve_text_selection_range(
            hay,
            "hello",
            Some("again, "),
            None,
            TextSelectionType::CursorBefore,
        )
        .expect("cursor before");
        assert_eq!((c_before, c_before_len), (26, 0));

        let (c_after, c_after_len) = resolve_text_selection_range(
            hay,
            "hello",
            Some("again, "),
            None,
            TextSelectionType::CursorAfter,
        )
        .expect("cursor after");
        assert_eq!((c_after, c_after_len), (31, 0));
    }

    #[test]
    fn ax_tree_diff_computes_added_changed_removed_and_unchanged() {
        use crate::types::compute_ax_diff;

        let make_node = |id: &str, name: &str, val: Option<&str>| AxNode {
            id: id.to_owned(),
            role: "AXButton".to_owned(),
            name: Some(name.to_owned()),
            value: val.map(str::to_owned),
            bounds: Some(RectI32::new(10, 20, 80, 24)),
            enabled: true,
            focused: false,
            checked: None,
            expanded: None,
            is_password: false,
            supports_press: true,
            supports_set_value: false,
            actions: vec!["AXPress".to_owned()],
        };
        let prev = vec![
            make_node("ax1:1", "Save", None),
            make_node("ax1:2", "Status", Some("Idle")),
            make_node("ax1:3", "Cancel", None),
        ];
        let curr = vec![
            make_node("ax2:1", "Save", None),
            make_node("ax2:2", "Status", Some("Saved")),
            make_node("ax2:4", "Share", None),
        ];
        let diff = compute_ax_diff(Some(&prev), &curr, Some("w1"), false);
        assert_eq!(diff.mode, "diff");
        assert_eq!(diff.unchanged_count, 1);
        assert_eq!(diff.changed.len(), 1);
        assert_eq!(diff.changed[0].value.as_deref(), Some("Saved"));
        assert_eq!(diff.added.len(), 1);
        assert_eq!(diff.added[0].name.as_deref(), Some("Share"));
        assert_eq!(diff.removed_ids.len(), 1);
        assert_eq!(diff.removed_ids[0], "ax1:3");
    }

    #[tokio::test]
    async fn batch_return_state_and_display_selection_work() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(100),
            executed: AtomicUsize::new(0),
        });
        let runtime = BatchRuntime::new(
            backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowOnce,
                AtomicUsize::new(0),
            )),
            None,
        );
        runtime
            .set_thread_display("th_1", Some("display_2".to_owned()), true)
            .await;
        assert_eq!(
            runtime.thread_display("th_1").await,
            Some(("display_2".to_owned(), true))
        );

        let report = runtime
            .execute_batch(BatchRequest {
                title: "compact post state".to_owned(),
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![
                    ComputerAction::Wait { duration_ms: 1 },
                    ComputerAction::AxPress {
                        element_id: "btn_1".to_owned(),
                    },
                ],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::Compact,
            })
            .await;
        assert_eq!(report.failed_actions, 0);
        assert!(report.post_state.is_some());
        assert!(!report.steps[0].receipt.action_sent());
        assert_eq!(report.steps[0].receipt.retry_hint(), "never");
        assert!(report.steps[1].receipt.action_sent());
        assert_eq!(report.steps[1].receipt.retry_hint(), "reobserve");
    }

    struct VisualMockBackend {
        inner: MockBackend,
        ax_nodes: Vec<AxNode>,
    }

    impl PlatformBackend for VisualMockBackend {
        fn execution_tier(&self) -> ExecutionTier {
            self.inner.execution_tier()
        }
        fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
            self.inner.check_permissions()
        }
        fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
            self.inner.list_displays()
        }
        fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
            self.inner.list_windows()
        }
        fn inspect_target<'a>(
            &'a self,
            action: &'a ComputerAction,
            window_id: Option<&'a str>,
        ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
            self.inner.inspect_target(action, window_id)
        }
        fn capture_rgba(
            &self,
            window_id: Option<&str>,
        ) -> BoxFuture<'_, Result<crate::backend::RawCaptureFrame, BackendError>> {
            self.inner.capture_rgba(window_id)
        }
        fn ax_snapshot(
            &self,
            _window_id: Option<&str>,
            _max_depth: u8,
        ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
            let nodes = self.ax_nodes.clone();
            Box::pin(async move { Ok(nodes) })
        }
        fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
            self.inner.cursor_position()
        }
        fn execute_action<'a>(
            &'a self,
            action: &'a ComputerAction,
            target: &'a TargetContext,
            magic: u64,
        ) -> BoxFuture<'a, Result<crate::ActionExecution, BackendError>> {
            self.inner.execute_action(action, target, magic)
        }
    }

    #[tokio::test]
    async fn visual_bus_emits_target_bound_and_exact_pointer_and_key_events() {
        use crate::types::ScrollDirection;
        use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus};

        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(4242),
            executed: AtomicUsize::new(0),
        });
        let bus = CuaVisualEventBus::new();
        let runtime = BatchRuntime::new(
            backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowForSession,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        let report = runtime
            .execute_batch(BatchRequest {
                title: "visual batch".to_owned(),
                thread_id: "th_visual_1".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![
                    ComputerAction::MouseMove {
                        coordinate: [120, 240],
                    },
                    ComputerAction::Click {
                        button: MouseButton::Left,
                        coordinate: Some([120, 240]),
                        clicks: 2,
                        modifiers: Vec::new(),
                    },
                    ComputerAction::Drag {
                        start: [10, 20],
                        end: [300, 400],
                        modifiers: Vec::new(),
                    },
                    ComputerAction::Scroll {
                        direction: ScrollDirection::Down,
                        amount: 3,
                        coordinate: Some([200, 250]),
                        modifiers: Vec::new(),
                    },
                    ComputerAction::Type {
                        text: "hello".to_owned(),
                    },
                    ComputerAction::Key {
                        combo: "cmd+v".to_owned(),
                        repeat: 1,
                    },
                ],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(report.failed_actions, 0);
        let events = bus.drain();
        assert_eq!(
            events.len(),
            7,
            "expected 1 TargetBound + 6 action events, got {events:?}"
        );
        assert_eq!(
            events[0],
            CuaVisualEvent::TargetBound {
                thread_id: "th_visual_1".to_owned(),
                pid: Some(4242),
                window_id: Some("w1".to_owned()),
                app_name: "Notes".to_owned(),
            }
        );
        assert_eq!(
            events[1],
            CuaVisualEvent::PointerMove {
                thread_id: "th_visual_1".to_owned(),
                x: 120.0,
                y: 240.0,
                action_title: Some("移动光标".to_owned()),
            }
        );
        assert_eq!(
            events[2],
            CuaVisualEvent::PointerClick {
                thread_id: "th_visual_1".to_owned(),
                x: 120.0,
                y: 240.0,
                double_click: true,
                action_title: Some("双击坐标".to_owned()),
            }
        );
        assert_eq!(
            events[3],
            CuaVisualEvent::PointerDrag {
                thread_id: "th_visual_1".to_owned(),
                from: (10.0, 20.0),
                to: (300.0, 400.0),
                action_title: Some("拖拽".to_owned()),
            }
        );
        assert_eq!(
            events[4],
            CuaVisualEvent::PointerScroll {
                thread_id: "th_visual_1".to_owned(),
                x: 200.0,
                y: 250.0,
                action_title: Some("向下滚动".to_owned()),
            }
        );
        assert!(matches!(
            &events[5],
            CuaVisualEvent::KeyAction {
                thread_id,
                action_title: Some(title),
                ..
            } if thread_id == "th_visual_1" && title.contains("输入")
        ));
        assert_eq!(
            events[6],
            CuaVisualEvent::KeyAction {
                thread_id: "th_visual_1".to_owned(),
                x: None,
                y: None,
                action_title: Some("按键 ⌘V".to_owned()),
            }
        );
    }

    #[tokio::test]
    async fn visual_bus_emits_ax_bounds_center_and_redacts_password_fields() {
        use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus};

        let backend = Arc::new(VisualMockBackend {
            inner: MockBackend {
                target_app: AppIdentity::MacOs {
                    bundle_id: "com.apple.Notes".to_owned(),
                    team_id: None,
                    code_signed: true,
                },
                target_pid: AtomicUsize::new(5150),
                executed: AtomicUsize::new(0),
            },
            ax_nodes: vec![
                AxNode {
                    id: "ax:save".to_owned(),
                    role: "AXButton".to_owned(),
                    name: Some("保存".to_owned()),
                    value: None,
                    bounds: Some(RectI32::new(100, 200, 80, 40)),
                    enabled: true,
                    focused: false,
                    checked: None,
                    expanded: None,
                    is_password: false,
                    supports_press: true,
                    supports_set_value: false,
                    actions: vec!["AXPress".to_owned()],
                },
                AxNode {
                    id: "ax:pwd".to_owned(),
                    role: "AXTextField".to_owned(),
                    name: Some("密码".to_owned()),
                    value: None,
                    bounds: Some(RectI32::new(100, 300, 200, 30)),
                    enabled: true,
                    focused: true,
                    checked: None,
                    expanded: None,
                    is_password: true,
                    supports_press: false,
                    supports_set_value: true,
                    actions: Vec::new(),
                },
            ],
        });
        let bus = CuaVisualEventBus::new();
        let runtime = BatchRuntime::new(
            backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowForSession,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        let report = runtime
            .execute_batch(BatchRequest {
                title: "ax visual".to_owned(),
                thread_id: "th_ax".to_owned(),
                run_id: "run_ax".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![
                    ComputerAction::AxPress {
                        element_id: "ax:save".to_owned(),
                    },
                    ComputerAction::AxSetValue {
                        element_id: "ax:pwd".to_owned(),
                        value: "super-secret-pass".to_owned(),
                    },
                ],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(report.failed_actions, 0);
        let events = bus.drain();
        assert_eq!(
            events.len(),
            3,
            "expected TargetBound + 2 AX events: {events:?}"
        );
        assert_eq!(
            events[1],
            CuaVisualEvent::PointerClick {
                thread_id: "th_ax".to_owned(),
                x: 140.0,
                y: 220.0,
                double_click: false,
                action_title: Some("点击「保存」".to_owned()),
            }
        );
        match &events[2] {
            CuaVisualEvent::KeyAction {
                thread_id,
                x,
                y,
                action_title: Some(title),
            } => {
                assert_eq!(thread_id, "th_ax");
                assert_eq!(*x, Some(200.0));
                assert_eq!(*y, Some(315.0));
                assert!(!title.contains("super-secret-pass"));
                assert_eq!(title, "输入文本");
            }
            other => panic!("expected redacted KeyAction at AX center, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn visual_bus_falls_back_to_default_thread_id_and_skips_blocked_actions() {
        use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus};

        // 1. Blank thread_id falls back to "default".
        let ok_backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(101),
            executed: AtomicUsize::new(0),
        });
        let bus = CuaVisualEventBus::new();
        let runtime = BatchRuntime::new(
            ok_backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowOnce,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        let report = runtime
            .execute_batch(BatchRequest {
                title: "blank thread".to_owned(),
                thread_id: "   ".to_owned(),
                run_id: "run_1".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![ComputerAction::Click {
                    button: MouseButton::Left,
                    coordinate: Some([50, 60]),
                    clicks: 1,
                    modifiers: Vec::new(),
                }],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(report.failed_actions, 0);
        let events = bus.drain();
        assert!(events.iter().all(|e| e.thread_id() == "default"));
        assert!(events.iter().any(|e| matches!(
            e,
            CuaVisualEvent::PointerClick {
                thread_id,
                x,
                y,
                double_click: false,
                ..
            } if thread_id == "default" && *x == 50.0 && *y == 60.0
        )));

        // 2. Hard-blocked terminal emits zero visual events.
        let blocked_backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Terminal".to_owned(),
                team_id: None,
                code_signed: true,
            },
            target_pid: AtomicUsize::new(202),
            executed: AtomicUsize::new(0),
        });
        let blocked_runtime = BatchRuntime::new(
            blocked_backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowForSession,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        let blocked_report = blocked_runtime
            .execute_batch(BatchRequest {
                title: "blocked click".to_owned(),
                thread_id: "th_blocked".to_owned(),
                run_id: "run_2".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![ComputerAction::Click {
                    button: MouseButton::Left,
                    coordinate: Some([10, 20]),
                    clicks: 1,
                    modifiers: Vec::new(),
                }],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(blocked_report.failed_actions, 1);
        assert!(
            bus.drain().is_empty(),
            "blocked actions must never emit visual cursor events"
        );
    }

    #[tokio::test]
    async fn visual_bus_redacts_key_combo_on_password_fields_and_formats_edge_cases() {
        use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus};

        struct PasswordFieldBackend {
            inner: MockBackend,
        }

        impl PlatformBackend for PasswordFieldBackend {
            fn execution_tier(&self) -> ExecutionTier {
                self.inner.execution_tier()
            }
            fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
                self.inner.check_permissions()
            }
            fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
                self.inner.list_displays()
            }
            fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
                self.inner.list_windows()
            }
            fn inspect_target<'a>(
                &'a self,
                action: &'a ComputerAction,
                window_id: Option<&'a str>,
            ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
                Box::pin(async move {
                    let mut ctx = self.inner.inspect_target(action, window_id).await?;
                    ctx.is_password_field = true;
                    Ok(ctx)
                })
            }
            fn capture_rgba(
                &self,
                window_id: Option<&str>,
            ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
                self.inner.capture_rgba(window_id)
            }
            fn ax_snapshot(
                &self,
                window_id: Option<&str>,
                max_depth: u8,
            ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
                self.inner.ax_snapshot(window_id, max_depth)
            }
            fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
                self.inner.cursor_position()
            }
            fn execute_action<'a>(
                &'a self,
                action: &'a ComputerAction,
                target: &'a TargetContext,
                magic: u64,
            ) -> BoxFuture<'a, Result<crate::ActionExecution, BackendError>> {
                self.inner.execute_action(action, target, magic)
            }
        }

        let backend = Arc::new(PasswordFieldBackend {
            inner: MockBackend {
                target_app: AppIdentity::MacOs {
                    bundle_id: "com.apple.Notes".to_owned(),
                    team_id: None,
                    code_signed: true,
                },
                target_pid: AtomicUsize::new(700),
                executed: AtomicUsize::new(0),
            },
        });
        let bus = CuaVisualEventBus::new();
        let runtime = BatchRuntime::new(
            backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowForSession,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        let report = runtime
            .execute_batch(BatchRequest {
                title: "password keys".to_owned(),
                thread_id: "th_pwd_keys".to_owned(),
                run_id: "run_pwd".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w1".to_owned()),
                actions: vec![
                    ComputerAction::Key {
                        combo: "s".to_owned(),
                        repeat: 1,
                    },
                    ComputerAction::HoldKey {
                        combo: "shift+a".to_owned(),
                        duration_ms: 50,
                    },
                    ComputerAction::Click {
                        button: MouseButton::Middle,
                        coordinate: Some([10, 20]),
                        clicks: 1,
                        modifiers: Vec::new(),
                    },
                ],
                max_long_edge: DEFAULT_MAX_LONG_EDGE,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;

        assert_eq!(report.failed_actions, 0);
        let events = bus.drain();
        assert_eq!(
            events[1],
            CuaVisualEvent::KeyAction {
                thread_id: "th_pwd_keys".to_owned(),
                x: None,
                y: None,
                action_title: Some("按键".to_owned()),
            }
        );
        assert_eq!(
            events[2],
            CuaVisualEvent::KeyAction {
                thread_id: "th_pwd_keys".to_owned(),
                x: None,
                y: None,
                action_title: Some("按键".to_owned()),
            }
        );
        assert_eq!(
            events[3],
            CuaVisualEvent::PointerClick {
                thread_id: "th_pwd_keys".to_owned(),
                x: 10.0,
                y: 20.0,
                double_click: false,
                action_title: Some("中键点击".to_owned()),
            }
        );

        // Literal `+` combo formatting and snippet truncation edge cases.
        assert_eq!(format_key_combo_badge("+"), "+");
        assert_eq!(format_key_combo_badge("cmd++"), "⌘+");
        assert_eq!(format_key_combo_badge("cmd+shift++"), "⌘⇧+");
        assert_eq!(format_key_combo_badge("cmd + +"), "⌘+");
        assert_eq!(
            concise_text_snippet("hello world 12345").as_deref(),
            Some("hello world…")
        );
        assert_eq!(
            concise_text_snippet("123456789012   ").as_deref(),
            Some("123456789012")
        );
        assert_eq!(
            concise_text_snippet(&"x".repeat(100_000)).as_deref(),
            Some("xxxxxxxxxxxx…")
        );
    }

    #[tokio::test]
    async fn visual_bus_emits_projected_logical_coordinates_for_click_image() {
        use crate::visual_events::{CuaVisualEvent, CuaVisualEventBus};

        struct RetinaOffsetBackend {
            app: AppIdentity,
        }

        impl PlatformBackend for RetinaOffsetBackend {
            fn execution_tier(&self) -> ExecutionTier {
                ExecutionTier::DirectHost
            }
            fn check_permissions(&self) -> BoxFuture<'_, Result<PermissionStatus, BackendError>> {
                Box::pin(async {
                    Ok(PermissionStatus {
                        os: "macos".to_owned(),
                        screen_capture: PermissionState::Granted,
                        accessibility: PermissionState::Granted,
                        input_injection: PermissionState::Granted,
                        input_monitoring: PermissionState::Granted,
                        recommended_tier: ExecutionTier::DirectHost,
                        guidance: Vec::new(),
                    })
                })
            }
            fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
                Box::pin(async {
                    Ok(vec![DisplayInfo {
                        id: "d_left".to_owned(),
                        name: "Left Retina".to_owned(),
                        origin_x: -400,
                        origin_y: 100,
                        logical_width: 200,
                        logical_height: 100,
                        physical_width: 400,
                        physical_height: 200,
                        scale_factor: 2.0,
                        is_primary: false,
                    }])
                })
            }
            fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
                let app = self.app.clone();
                Box::pin(async move {
                    Ok(vec![WindowInfo {
                        window_id: "w_retina".to_owned(),
                        pid: 909,
                        title: "Notes".to_owned(),
                        app_name: "Notes".to_owned(),
                        identity: app,
                        bounds: RectI32::new(-400, 100, 200, 100),
                        is_focused: true,
                        is_minimized: false,
                        is_sensitive_excluded: false,
                        subrole: Some("AXStandardWindow".to_owned()),
                        text_preview: None,
                        is_main: true,
                        onscreen: true,
                    }])
                })
            }
            fn inspect_target<'a>(
                &'a self,
                action: &'a ComputerAction,
                _window_id: Option<&'a str>,
            ) -> BoxFuture<'a, Result<TargetContext, BackendError>> {
                let app = self.app.clone();
                Box::pin(async move {
                    Ok(TargetContext {
                        window: Some(WindowInfo {
                            window_id: "w_retina".to_owned(),
                            pid: 909,
                            title: "Notes".to_owned(),
                            app_name: "Notes".to_owned(),
                            identity: app,
                            bounds: RectI32::new(-400, 100, 200, 100),
                            is_focused: true,
                            is_minimized: false,
                            is_sensitive_excluded: false,
                            subrole: Some("AXStandardWindow".to_owned()),
                            text_preview: None,
                            is_main: true,
                            onscreen: true,
                        }),
                        coordinate: action.target_coordinate(),
                        window_scoped: true,
                        ..Default::default()
                    })
                })
            }
            fn capture_rgba(
                &self,
                _window_id: Option<&str>,
            ) -> BoxFuture<'_, Result<RawCaptureFrame, BackendError>> {
                Box::pin(async {
                    Ok(RawCaptureFrame {
                        width: 400,
                        height: 200,
                        rgba: vec![120u8; 400 * 200 * 4],
                        freshness: CaptureFreshness::Verified,
                        scope: CaptureScope::Window,
                        display: DisplayInfo {
                            id: "d_left".to_owned(),
                            name: "Left Retina".to_owned(),
                            origin_x: -400,
                            origin_y: 100,
                            logical_width: 200,
                            logical_height: 100,
                            physical_width: 400,
                            physical_height: 200,
                            scale_factor: 2.0,
                            is_primary: false,
                        },
                        sensitive_rects: Vec::new(),
                    })
                })
            }
            fn ax_snapshot(
                &self,
                _window_id: Option<&str>,
                _max_depth: u8,
            ) -> BoxFuture<'_, Result<Vec<AxNode>, BackendError>> {
                Box::pin(async { Ok(Vec::new()) })
            }
            fn cursor_position(&self) -> BoxFuture<'_, Result<[i32; 2], BackendError>> {
                Box::pin(async { Ok([-300, 150]) })
            }
            fn execute_action<'a>(
                &'a self,
                action: &'a ComputerAction,
                _target: &'a TargetContext,
                _magic: u64,
            ) -> BoxFuture<'a, Result<crate::ActionExecution, BackendError>> {
                Box::pin(async move {
                    Ok(crate::ActionExecution::submitted(format!(
                        "ok:{}",
                        action.kind_name()
                    )))
                })
            }
        }

        let backend = Arc::new(RetinaOffsetBackend {
            app: AppIdentity::MacOs {
                bundle_id: "com.apple.Notes".to_owned(),
                team_id: None,
                code_signed: true,
            },
        });
        let bus = CuaVisualEventBus::new();
        let runtime = BatchRuntime::new(
            backend,
            PolicyEngine::new(
                ComputerUseRequirements::default(),
                ComputerUseConfig::default(),
            ),
            DesktopLeaseManager::new(),
            KillSwitch::new("Ctrl+Shift+Esc"),
            Arc::new(FixedApproval(
                ApprovalOutcome::AllowForSession,
                AtomicUsize::new(0),
            )),
            None,
        )
        .with_visual_bus(Some(Arc::clone(&bus)));

        // Image is 400x200 mapped to logical rect (-400, 100, 200x100) => scale 2x.
        // Clicking image pixel [100, 60] projects to logical [-400 + 50, 100 + 30] = [-350, 130].
        let shot_report = runtime
            .execute_batch(BatchRequest {
                title: "shot".to_owned(),
                thread_id: "th_click_img".to_owned(),
                run_id: "run_ci".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w_retina".to_owned()),
                actions: vec![ComputerAction::Screenshot {
                    window_id: Some("w_retina".to_owned()),
                }],
                max_long_edge: 400,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(shot_report.failed_actions, 0);
        let shot_id = shot_report.steps[0]
            .screenshot_id
            .clone()
            .expect("screenshot_id");
        drop(bus.drain());

        let click_report = runtime
            .execute_batch(BatchRequest {
                title: "click image".to_owned(),
                thread_id: "th_click_img".to_owned(),
                run_id: "run_ci".to_owned(),
                desktop_target: "direct-host".to_owned(),
                window_id: Some("w_retina".to_owned()),
                actions: vec![ComputerAction::ClickImage {
                    screenshot_id: Some(shot_id),
                    coordinate: [100, 60],
                    button: MouseButton::Left,
                    clicks: 1,
                    modifiers: Vec::new(),
                }],
                max_long_edge: 400,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
                return_state: ReturnStateMode::None,
            })
            .await;
        assert_eq!(click_report.failed_actions, 0);
        let events = bus.drain();
        assert!(
            events.iter().any(|ev| {
                *ev == CuaVisualEvent::PointerClick {
                    thread_id: "th_click_img".to_owned(),
                    x: -350.0,
                    y: 130.0,
                    double_click: false,
                    action_title: Some("点击坐标".to_owned()),
                }
            }),
            "expected ClickImage PointerClick at projected (-350, 130), got {events:?}"
        );
    }
}
