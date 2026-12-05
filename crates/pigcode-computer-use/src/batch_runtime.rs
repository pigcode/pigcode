//! Codex-parity single-turn batch execution runtime (`computer_run`).
//!
//! Enforces:
//! - Exclusive desktop RAII lease per target;
//! - Pre-step kill-switch & hardware takeover check;
//! - Pre-action live target inspection + layered deny-wins policy check (anti-race);
//! - Pluggable [`ApprovalGate`] (ready to wire directly to Host `ApprovalBridge` after Phase 0 rebase);
//! - Stop-on-first-failure with canonical backfill for all remaining actions;
//! - Guarded screenshot byte budgeting (`<= 4 MiB` per batch response) and redacted JSONL audit trail.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::backend::{BoxFuture, PlatformBackend};
use crate::geometry::CaptureTransform;
use crate::imaging::{
    DEFAULT_MAX_IMAGE_BYTES, DEFAULT_MAX_LONG_EDGE, DEFAULT_MAX_TOOL_RESPONSE_BYTES,
    EncodedScreenshot, crop_rgba, encode_screenshot_guarded, redact_rectangles_rgba,
};
use crate::policy::{AppIdentity, PolicyDecision, PolicyEngine, RiskLevel};
use crate::session_guard::{AuditEntry, AuditLogger, DesktopLeaseManager, KillSwitch};
use crate::types::ComputerAction;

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
    pub actions: Vec<ComputerAction>,
    #[serde(default = "default_max_long_edge")]
    pub max_long_edge: u32,
    #[serde(default = "default_max_total_image_bytes")]
    pub max_total_image_bytes: usize,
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
    pub steps: Vec<BatchStepOutcome>,
}

/// Stateful Computer Use batch runtime orchestrating backend, policy, lease, kill-switch, and audit log.
pub struct BatchRuntime {
    backend: Arc<dyn PlatformBackend>,
    policy: Arc<Mutex<PolicyEngine>>,
    leases: DesktopLeaseManager,
    kill_switch: KillSwitch,
    approval_gate: Arc<dyn ApprovalGate>,
    audit_logger: Option<AuditLogger>,
    last_transform: Arc<Mutex<Option<CaptureTransform>>>,
}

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
            last_transform: Arc::new(Mutex::new(None)),
        }
    }

    /// Hot-reloads `<profileDir>/computer-use.json` and enterprise `requirements.toml` while
    /// keeping existing per-session app grants intact.
    pub async fn reload_policy_from_disk(&self, profile_dir: &std::path::Path) {
        self.policy.lock().await.reload_from_disk(profile_dir);
    }

    /// Executes `request.actions` strictly sequentially, stopping on first failure/denial/kill-switch.
    pub async fn execute_batch(&self, request: BatchRequest) -> BatchExecutionReport {
        let total_actions = request.actions.len();
        let lease = match self.leases.acquire(&request.desktop_target) {
            Ok(lease) => lease,
            Err(err) => {
                return build_aborted_report(
                    request.title,
                    &request.actions,
                    0,
                    err.to_string(),
                    Vec::new(),
                );
            }
        };

        let mut steps = Vec::with_capacity(total_actions);
        let mut total_image_bytes: usize = 0;

        for (index, action) in request.actions.iter().enumerate() {
            if self.kill_switch.is_tripped() {
                let reason = format!(
                    "已触发急停开关（{:?}），终止剩余桌面操作",
                    self.kill_switch.snapshot().reason
                );
                drop(lease);
                return build_aborted_report(request.title, &request.actions, index, reason, steps);
            }

            let step_result = self
                .execute_single_step(index, action, &request, &mut total_image_bytes)
                .await;

            match step_result {
                Ok(outcome) => steps.push(outcome),
                Err(err_msg) => {
                    let first_line = err_msg.lines().next().unwrap_or(&err_msg).to_owned();
                    steps.push(BatchStepOutcome {
                        index,
                        action_kind: action.kind_name().to_owned(),
                        ok: false,
                        skipped: false,
                        text: err_msg,
                        screenshot: None,
                    });
                    for (rem_idx, rem_action) in request.actions.iter().enumerate().skip(index + 1)
                    {
                        steps.push(BatchStepOutcome {
                            index: rem_idx,
                            action_kind: rem_action.kind_name().to_owned(),
                            ok: false,
                            skipped: true,
                            text: NOT_EXECUTED_AFTER_FAILURE_MSG.to_owned(),
                            screenshot: None,
                        });
                    }
                    drop(lease);
                    return summarize_report(request.title, total_actions, Some(first_line), steps);
                }
            }
        }

        drop(lease);
        summarize_report(request.title, total_actions, None, steps)
    }

    async fn execute_single_step(
        &self,
        index: usize,
        action: &ComputerAction,
        request: &BatchRequest,
        total_image_bytes: &mut usize,
    ) -> Result<BatchStepOutcome, String> {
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
            return Err(reason);
        }

        // 1. Live anti-race target inspection for mutating actions.
        let target_ctx = if action.is_read_only() {
            Default::default()
        } else {
            self.backend
                .inspect_target(action.target_coordinate())
                .await
                .map_err(|e| e.to_string())?
        };

        let tier = self.backend.execution_tier();
        let (risk_level, app_decision, target_identity) = {
            let policy = self.policy.lock().await;
            let risk = policy.classify_action(action, &target_ctx, tier);
            let identity = target_ctx.window.as_ref().map(|w| w.identity.clone());
            let decision = match &identity {
                Some(id) if !action.is_read_only() => policy.evaluate_app(id),
                _ => PolicyDecision::Allow,
            };
            (risk, decision, identity)
        };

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
                return Err(reason);
            }
            PolicyDecision::PromptUser { can_persist } => {
                let prompt = ApprovalPrompt {
                    thread_id: request.thread_id.clone(),
                    run_id: request.run_id.clone(),
                    action_kind: action.kind_name().to_owned(),
                    risk_level,
                    app_identity: target_identity.clone(),
                    summary: format!("允许操控应用执行 `{}`", action.kind_name()),
                    can_persist_app_grant: can_persist,
                };
                match self.approval_gate.request_approval(prompt).await? {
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
                        return Err("用户拒绝了该应用的控制请求".to_owned());
                    }
                    ApprovalOutcome::AllowForSession => {
                        if let Some(id) = &target_identity {
                            self.policy.lock().await.grant_for_session(id);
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
            if self.approval_gate.request_approval(prompt).await? == ApprovalOutcome::Deny {
                self.record_audit(
                    request,
                    action,
                    risk_level,
                    target_identity,
                    "l3_denied",
                    None,
                    target_ctx.is_password_field,
                );
                return Err("用户拒绝了高危桌面操作".to_owned());
            }
        }

        // 3. Execute action against OS backend.
        let mut screenshot_out: Option<EncodedScreenshot> = None;
        let text = match action {
            ComputerAction::Wait { duration_ms } => {
                let capped = (*duration_ms).min(300_000);
                tokio::time::sleep(Duration::from_millis(capped)).await;
                format!("waited {capped}ms")
            }
            ComputerAction::ListWindows => {
                let windows = self
                    .backend
                    .list_windows()
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&windows).map_err(|e| e.to_string())?
            }
            ComputerAction::AxSnapshot {
                window_id,
                max_depth,
            } => {
                let nodes = self
                    .backend
                    .ax_snapshot(window_id.as_deref(), *max_depth)
                    .await
                    .map_err(|e| e.to_string())?;
                serde_json::to_string(&nodes).map_err(|e| e.to_string())?
            }
            ComputerAction::CursorPosition => {
                let [x, y] = self
                    .backend
                    .cursor_position()
                    .await
                    .map_err(|e| e.to_string())?;
                format!("X={x}, Y={y}")
            }
            ComputerAction::Screenshot { window_id } => {
                let mut raw = self
                    .backend
                    .capture_rgba(window_id.as_deref())
                    .await
                    .map_err(|e| e.to_string())?;
                redact_rectangles_rgba(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects)
                    .map_err(|e| e.to_string())?;
                let remaining = request
                    .max_total_image_bytes
                    .saturating_sub(*total_image_bytes)
                    .min(DEFAULT_MAX_IMAGE_BYTES);
                if remaining < 16 * 1024 {
                    return Err("本回合截图总字节预算已耗尽（上限 4 MiB）".to_owned());
                }
                let encoded = encode_screenshot_guarded(
                    &raw.rgba,
                    raw.width,
                    raw.height,
                    request.max_long_edge,
                    remaining,
                )
                .map_err(|e| e.to_string())?;
                *total_image_bytes = total_image_bytes.saturating_add(encoded.bytes.len());

                let transform = CaptureTransform::from_display(
                    &raw.display,
                    raw.width,
                    raw.height,
                    encoded.width,
                    encoded.height,
                );
                *self.last_transform.lock().await = Some(transform);

                let summary = format!(
                    "captured {}x{} screenshot ({} bytes)",
                    encoded.width,
                    encoded.height,
                    encoded.bytes.len()
                );
                screenshot_out = Some(encoded);
                summary
            }
            ComputerAction::Zoom { region } => {
                let mut raw = self
                    .backend
                    .capture_rgba(None)
                    .await
                    .map_err(|e| e.to_string())?;
                redact_rectangles_rgba(&mut raw.rgba, raw.width, raw.height, &raw.sensitive_rects)
                    .map_err(|e| e.to_string())?;
                let crop_rect = {
                    let guard = self.last_transform.lock().await;
                    if let Some(t) = guard.as_ref() {
                        t.zoom_region_to_capture_rect(*region)
                    } else {
                        let fallback = CaptureTransform::from_display(
                            &raw.display,
                            raw.width,
                            raw.height,
                            raw.width,
                            raw.height,
                        );
                        fallback.zoom_region_to_capture_rect(*region)
                    }
                };
                let (cropped, cw, ch) = crop_rgba(&raw.rgba, raw.width, raw.height, crop_rect)
                    .map_err(|e| e.to_string())?;
                let remaining = request
                    .max_total_image_bytes
                    .saturating_sub(*total_image_bytes)
                    .min(DEFAULT_MAX_IMAGE_BYTES);
                let encoded =
                    encode_screenshot_guarded(&cropped, cw, ch, request.max_long_edge, remaining)
                        .map_err(|e| e.to_string())?;
                *total_image_bytes = total_image_bytes.saturating_add(encoded.bytes.len());
                let summary = format!(
                    "zoomed region {:?} -> {}x{} ({} bytes)",
                    region,
                    encoded.width,
                    encoded.height,
                    encoded.bytes.len()
                );
                screenshot_out = Some(encoded);
                summary
            }
            _ => self
                .backend
                .execute_action(action, self.kill_switch.synthetic_event_magic())
                .await
                .map_err(|e| e.to_string())?,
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
            action_kind: action.kind_name().to_owned(),
            ok: true,
            skipped: false,
            text,
            screenshot: screenshot_out,
        })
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
            ComputerAction::Type { .. } | ComputerAction::AxSetValue { .. }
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

fn build_aborted_report(
    title: String,
    actions: &[ComputerAction],
    fail_index: usize,
    reason: String,
    mut steps: Vec<BatchStepOutcome>,
) -> BatchExecutionReport {
    let first_line = reason.lines().next().unwrap_or(&reason).to_owned();
    for (idx, action) in actions.iter().enumerate().skip(fail_index) {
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
        steps,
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
                    recommended_tier: ExecutionTier::DirectHost,
                    guidance: Vec::new(),
                })
            })
        }
        fn list_displays(&self) -> BoxFuture<'_, Result<Vec<DisplayInfo>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn list_windows(&self) -> BoxFuture<'_, Result<Vec<WindowInfo>, BackendError>> {
            Box::pin(async { Ok(Vec::new()) })
        }
        fn inspect_target(
            &self,
            _coordinate: Option<[i32; 2]>,
        ) -> BoxFuture<'_, Result<TargetContext, BackendError>> {
            let id = self.target_app.clone();
            Box::pin(async move {
                Ok(TargetContext {
                    window: Some(WindowInfo {
                        window_id: "w1".to_owned(),
                        pid: 100,
                        title: "Notes".to_owned(),
                        app_name: "Notes".to_owned(),
                        identity: id,
                        bounds: RectI32::new(0, 0, 800, 600),
                        is_focused: true,
                        is_minimized: false,
                        is_sensitive_excluded: false,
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
        fn execute_action(
            &self,
            action: &ComputerAction,
            _magic: u64,
        ) -> BoxFuture<'_, Result<String, BackendError>> {
            self.executed.fetch_add(1, Ordering::SeqCst);
            let name = action.kind_name().to_owned();
            Box::pin(async move { Ok(format!("executed {name}")) })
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

    #[tokio::test]
    async fn batch_stops_on_hard_blocked_terminal_and_backfills_remaining_steps() {
        let backend = Arc::new(MockBackend {
            target_app: AppIdentity::MacOs {
                bundle_id: "com.apple.Terminal".to_owned(),
                team_id: None,
                code_signed: true,
            },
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
            })
            .await;

        assert_eq!(report.succeeded_actions, 1);
        assert_eq!(report.failed_actions, 1);
        assert_eq!(report.skipped_actions, 1);
        assert_eq!(report.steps[2].text, NOT_EXECUTED_AFTER_FAILURE_MSG);
        assert_eq!(backend.executed.load(Ordering::SeqCst), 0);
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
                actions: vec![ComputerAction::Key {
                    combo: "Cmd+Q".to_owned(),
                    repeat: 1,
                }],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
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
                actions: vec![ComputerAction::Screenshot { window_id: None }],
                max_long_edge: 1280,
                max_total_image_bytes: DEFAULT_MAX_TOOL_RESPONSE_BYTES,
            })
            .await;

        assert_eq!(report.failed_actions, 1);
        assert!(report.first_error_line.unwrap().contains("急停"));
    }
}
