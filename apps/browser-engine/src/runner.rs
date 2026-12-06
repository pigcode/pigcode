//! `builtin:browser-use` multi-step batch runner (`browser_run`) over zero-port [`CdpSession`].
//!
//! Automatically attaches per-step Console/Network diagnostic deltas to every action result,
//! enforces [`SitePolicy`] + [`BrowserApprovalGate`], and supports `request_human` handoff.

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::{Origin, Url};

use crate::ax_prune::{
    BrowserNodeSource, DEFAULT_MAX_AX_BYTES, PrunedAxNode, PrunedAxSnapshot, SnapshotFilterOpts,
    prune_with_options,
};
use crate::cdp::{CdpSession, ConsoleDiagnostic, DiagnosticsDelta, NetworkRequestEntry};
use crate::profile::{SiteAccessDecision, SitePolicy};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

mod dom_controls;
mod interactions;
mod keyboard;

use keyboard::KeyStroke;

/// Named mouse buttons and keyboard modifiers for CDP pointer input.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum BrowserMouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl BrowserMouseButton {
    pub(super) const fn pressed_buttons(self) -> u8 {
        match self {
            Self::Left => 1,
            Self::Right => 2,
            Self::Middle => 4,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub enum BrowserModifier {
    #[serde(alias = "alt", alias = "option", alias = "Option")]
    Alt,
    #[serde(alias = "control", alias = "Ctrl", alias = "ctrl")]
    Control,
    #[serde(
        alias = "meta",
        alias = "Cmd",
        alias = "cmd",
        alias = "command",
        alias = "Command"
    )]
    Meta,
    #[serde(alias = "shift")]
    Shift,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BrowserClickOptions {
    #[serde(default)]
    pub button: BrowserMouseButton,
    #[serde(default)]
    pub modifiers: Vec<BrowserModifier>,
}

/// High-level semantic & visual browser actions exposed by `builtin:browser-use`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserAction {
    Navigate {
        url: String,
    },
    Snapshot {
        #[serde(default = "default_ax_budget")]
        max_bytes: usize,
        #[serde(default, alias = "interactiveOnly")]
        interactive_only: bool,
        #[serde(default, alias = "maxDepth", skip_serializing_if = "Option::is_none")]
        max_depth: Option<u8>,
    },
    #[serde(alias = "back")]
    GoBack,
    #[serde(alias = "forward")]
    GoForward,
    Reload,
    Screenshot {
        #[serde(default)]
        full_page: bool,
    },
    Click {
        /// Opaque ARIA reference from the latest `Snapshot`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        /// Fallback viewport coordinates for Canvas/WebGL controls without ARIA nodes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "dblclick")]
    DoubleClick {
        ref_id: String,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "tripleclick")]
    TripleClick {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "left_click_drag")]
    Drag {
        start: [f64; 2],
        end: [f64; 2],
    },
    Hover {
        ref_id: String,
    },
    Select {
        ref_id: String,
        value: String,
    },
    Fill {
        ref_id: String,
        text: String,
    },
    Wait {
        #[serde(default, alias = "waitForText")]
        text: Option<String>,
        #[serde(default, alias = "waitForSelector")]
        selector: Option<String>,
        #[serde(default, alias = "ms")]
        duration_ms: Option<u64>,
        #[serde(default = "default_wait_timeout", alias = "timeoutMs")]
        timeout_ms: u64,
    },
    Dialog {
        accept: bool,
        #[serde(default, alias = "promptText")]
        prompt_text: Option<String>,
    },
    Type {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    PressKey {
        key: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        modifiers: Vec<BrowserModifier>,
    },
    Scroll {
        #[serde(
            default,
            alias = "ref",
            alias = "refId",
            skip_serializing_if = "Option::is_none"
        )]
        ref_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        #[serde(default, alias = "deltaX", skip_serializing_if = "Option::is_none")]
        delta_x: Option<f64>,
        #[serde(default, alias = "deltaY", skip_serializing_if = "Option::is_none")]
        delta_y: Option<f64>,
    },
    ScrollTo {
        ref_id: String,
    },
    UploadFile {
        ref_id: String,
        paths: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_root: Option<String>,
    },
    Eval {
        expression: String,
    },
    RequestHuman {
        reason: String,
    },
}

const fn default_wait_timeout() -> u64 {
    5_000
}

const fn default_ax_budget() -> usize {
    DEFAULT_MAX_AX_BYTES
}

impl BrowserAction {
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "browser_navigate",
            Self::GoBack => "browser_go_back",
            Self::GoForward => "browser_go_forward",
            Self::Reload => "browser_reload",
            Self::Snapshot { .. } => "browser_snapshot",
            Self::Screenshot { .. } => "browser_screenshot",
            Self::Click { .. } => "browser_click",
            Self::DoubleClick { .. } => "browser_double_click",
            Self::TripleClick { .. } => "browser_triple_click",
            Self::Drag { .. } => "browser_drag",
            Self::Hover { .. } => "browser_hover",
            Self::Select { .. } => "browser_select",
            Self::Fill { .. } => "browser_fill",
            Self::Wait { .. } => "browser_wait",
            Self::Dialog { .. } => "browser_dialog",
            Self::Type { .. } => "browser_type",
            Self::PressKey { .. } => "browser_press_key",
            Self::Scroll { .. } => "browser_scroll",
            Self::ScrollTo { .. } => "browser_scroll_to",
            Self::UploadFile { .. } => "browser_upload_file",
            Self::Eval { .. } => "browser_eval",
            Self::RequestHuman { .. } => "browser_request_human",
        }
    }
}

/// Prompt delivered to the Host approval bridge for sensitive domains, `browser_eval`, or uploads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserApprovalPrompt {
    pub thread_id: String,
    pub run_id: String,
    pub tab_id: String,
    pub action_kind: String,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrowserApprovalOutcome {
    Allow,
    Deny,
}

/// Pluggable approval gate wired to Host `ApprovalBridge` after Phase 0 rebase.
pub trait BrowserApprovalGate: Send + Sync {
    fn request_approval<'a>(
        &'a self,
        prompt: BrowserApprovalPrompt,
    ) -> BoxFuture<'a, Result<BrowserApprovalOutcome, String>>;
}

/// Single-turn batch request for `browser_run`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserBatchRequest {
    pub thread_id: String,
    pub run_id: String,
    pub tab_id: String,
    pub actions: Vec<BrowserAction>,
    #[serde(default = "stop_on_navigation_by_default")]
    pub stop_on_navigation: bool,
}

const fn stop_on_navigation_by_default() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserStopReason {
    Navigation,
    Human,
    Dialog,
}

/// Outcome of one step inside [`BrowserBatchReport`], always carrying newly arrived Console/Network errors.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserStepResult {
    pub index: usize,
    pub action_kind: String,
    pub ok: bool,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<PrunedAxSnapshot>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_base64: Option<String>,
    pub diagnostics_delta: DiagnosticsDelta,
    #[serde(default)]
    pub awaiting_human: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserDialogSummary {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
}

/// Aggregated result of executing a [`BrowserBatchRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserBatchReport {
    pub tab_id: String,
    pub completed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_reason: Option<BrowserStopReason>,
    pub awaiting_human: bool,
    pub steps: Vec<BrowserStepResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<BrowserDialogSummary>,
}

/// Optional callback emitted before Agent clicks/types so Desktop can render a zero-DOM-pollution
/// Rune GPU highlight box around the active element.
pub type TargetHighlightSink = Arc<dyn Fn(Option<[f32; 4]>, Option<String>) + Send + Sync>;

#[derive(Clone, PartialEq, Eq)]
struct DocumentVersion {
    frame_id: String,
    loader_id: String,
    url: String,
    epoch: u64,
}

struct BatchDocument {
    revision: u64,
    document: Option<DocumentVersion>,
}

struct ResolvedRef {
    id: i64,
    document: DocumentVersion,
    source: BrowserNodeSource,
    checkbox: Option<i64>,
}

struct ObservedPage {
    #[allow(dead_code)]
    run_id: String,
    thread_id: String,
    document: DocumentVersion,
    snapshot: PrunedAxSnapshot,
    label_controls: BTreeMap<i64, i64>,
}

/// Drives one tab through [`CdpSession`] with ref resolution and policy enforcement.
pub struct BrowserRunner {
    cdp: Arc<CdpSession>,
    policy: SitePolicy,
    approval_gate: Arc<dyn BrowserApprovalGate>,
    highlight_sink: Option<TargetHighlightSink>,
    last_snapshot: Mutex<Option<ObservedPage>>,
    batch: Mutex<()>,
    current_url: Arc<Mutex<String>>,
    current_title: Arc<Mutex<String>>,
    local_chrome_origin: Option<Origin>,
}

impl BrowserRunner {
    #[must_use]
    pub fn new(
        cdp: Arc<CdpSession>,
        policy: SitePolicy,
        approval_gate: Arc<dyn BrowserApprovalGate>,
    ) -> Self {
        Self {
            cdp,
            policy,
            approval_gate,
            highlight_sink: None,
            last_snapshot: Mutex::new(None),
            batch: Mutex::new(()),
            current_url: Arc::new(Mutex::new("about:blank".to_owned())),
            current_title: Arc::new(Mutex::new(String::new())),
            local_chrome_origin: None,
        }
    }

    #[must_use]
    pub fn for_local_chrome(mut self, approved_url: &Url, title: String) -> Self {
        self.local_chrome_origin = Some(approved_url.origin());
        self.current_title = Arc::new(Mutex::new(title));
        self
    }

    #[must_use]
    pub fn with_highlight_sink(mut self, sink: TargetHighlightSink) -> Self {
        self.highlight_sink = Some(sink);
        self
    }

    /// Queries captured console messages (`log`/`info`/`debug`/`warning`/`error`) on this tab's `CdpSession`.
    #[must_use]
    pub fn query_console_messages(
        &self,
        only_errors: bool,
        pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<ConsoleDiagnostic> {
        self.cdp
            .query_console_messages(only_errors, pattern, limit, clear)
    }

    /// Queries captured HTTP network requests (`2xx`–`5xx` + transport failures) on this tab's `CdpSession`.
    #[must_use]
    pub fn query_network_requests(
        &self,
        only_errors: bool,
        url_pattern: Option<&str>,
        limit: usize,
        clear: bool,
    ) -> Vec<NetworkRequestEntry> {
        self.cdp
            .query_network_requests(only_errors, url_pattern, limit, clear)
    }

    /// Searches the full page Accessibility + DOM control tree for `query` (case-insensitive substring
    /// on role/name/value), returning up to `max_results` actionable `PrunedAxNode`s and binding them
    /// into `last_snapshot` so their `ref_id`s can be acted on immediately (aligned with `cc-haha` `find`).
    pub async fn find_elements(
        &self,
        query: &str,
        max_results: usize,
        thread_id: &str,
        run_id: &str,
    ) -> Result<Vec<PrunedAxNode>, String> {
        let _guard = self.batch.lock().await;
        if self.cdp.dialog_open() {
            return Err("JavaScript 对话框正在等待回应，请先处理对话框".into());
        }
        self.cdp
            .call("Page.enable", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let document = self.document().await?;
        drop(self.cdp.call("Accessibility.enable", json!({})).await);
        let raw = self
            .cdp
            .call("Accessibility.getFullAXTree", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let (controls, limited) = self.dom_controls(&document).await;
        self.require_document(&document).await?;
        let title = self.current_title.lock().await.clone();
        // Scan up to 512 KiB so below-the-fold controls are never missed.
        let full = prune_with_options(
            &raw,
            document.url.clone(),
            title,
            512 * 1024,
            &controls,
            limited,
            SnapshotFilterOpts {
                interactive_only: false,
                max_depth: 20,
            },
        );
        let label_controls = controls
            .iter()
            .filter_map(|c| Some((c.target, c.checkbox?)))
            .collect();
        let terms: Vec<String> = query
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .filter(|s| !s.is_empty())
            .collect();
        let matches: Vec<PrunedAxNode> = full
            .nodes
            .iter()
            .filter(|n| {
                if terms.is_empty() {
                    return n.interactive;
                }
                let hay = format!(
                    "{} {} {}",
                    n.role.to_ascii_lowercase(),
                    n.name.as_deref().unwrap_or("").to_ascii_lowercase(),
                    n.value.as_deref().unwrap_or("").to_ascii_lowercase()
                );
                terms.iter().all(|t| hay.contains(t))
            })
            .take(max_results.clamp(1, 50))
            .cloned()
            .collect();
        *self.last_snapshot.lock().await = Some(ObservedPage {
            run_id: run_id.to_owned(),
            thread_id: thread_id.to_owned(),
            document,
            snapshot: full,
            label_controls,
        });
        Ok(matches)
    }

    /// Extracts clean readable text from `<article>` / `<main>` / `document.body` inside an isolated
    /// execution world (safe on both built-in CEF and `local_chrome`, aligned with `cc-haha` `get_page_text`).
    pub async fn extract_page_text(&self, max_chars: usize) -> Result<Value, String> {
        let _guard = self.batch.lock().await;
        if self.cdp.dialog_open() {
            return Err("JavaScript 对话框正在等待回应，请先处理对话框".into());
        }
        self.cdp
            .call("Page.enable", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let doc = self.document().await?;
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": doc.frame_id, "worldName": "pigcode-page-text" }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let ctx_id = world["executionContextId"]
            .as_i64()
            .ok_or("缺少页面文本提取隔离上下文")?;
        const EXTRACT_JS: &str = r#"(() => {
            const root = document.querySelector('article, [role="main"], main') || document.body;
            const text = (root ? root.innerText : '') || '';
            return { title: document.title || '', url: location.href || '', text };
        })()"#;
        let eval = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": EXTRACT_JS,
                    "contextId": ctx_id,
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.require_document(&doc).await?;
        let val = &eval["result"]["value"];
        let raw_text = val["text"].as_str().unwrap_or("");
        let cap = max_chars.clamp(256, 100_000);
        let truncated = raw_text.chars().count() > cap;
        let text: String = raw_text.chars().take(cap).collect();
        Ok(json!({
            "url": val["url"].as_str().unwrap_or(&doc.url),
            "title": val["title"].as_str().unwrap_or(""),
            "text": text,
            "truncated": truncated,
            "untrustedWebContent": true,
        }))
    }

    fn emit_highlight(&self, rect: Option<[f32; 4]>, label: Option<String>) {
        if let Some(cb) = &self.highlight_sink {
            cb(rect, label);
        }
    }

    pub async fn run_batch(&self, req: BrowserBatchRequest) -> BrowserBatchReport {
        self.run_batch_with_approval(req, self.approval_gate.as_ref())
            .await
    }

    pub async fn run_batch_with_approval(
        &self,
        req: BrowserBatchRequest,
        approval: &dyn BrowserApprovalGate,
    ) -> BrowserBatchReport {
        let _batch = self.batch.lock().await;
        let mut steps = Vec::with_capacity(req.actions.len());
        let mut awaiting_human = false;
        let mut completed = true;
        let mut stopped_reason = None;
        let mut baseline = None;
        let track_navigation = req.actions.len() > 1;

        for (index, action) in req.actions.iter().enumerate() {
            let next = async {
                if track_navigation {
                    if let Some(start) = &baseline {
                        if self.batch_document_changed(start).await? {
                            *self.last_snapshot.lock().await = None;
                            if req.stop_on_navigation || self.cdp.main_frame_navigation_pending() {
                                return Ok(None);
                            }
                            baseline = Some(self.batch_document().await?);
                        }
                    } else {
                        baseline = Some(self.batch_document().await?);
                    }
                }
                self.execute_step(index, action, &req, approval)
                    .await
                    .map(Some)
            }
            .await;
            match next {
                Ok(None) => {
                    completed = false;
                    stopped_reason = Some(BrowserStopReason::Navigation);
                    break;
                }
                Ok(Some(step)) => {
                    let pause = step.awaiting_human;
                    if pause && step.action_kind != "browser_request_human" {
                        completed = false;
                    }
                    steps.push(step);
                    if pause {
                        stopped_reason = Some(BrowserStopReason::Human);
                        awaiting_human = true;
                        break;
                    }
                    if self.cdp.dialog_open() {
                        if let Some(step) = steps.last_mut() {
                            step.summary.push_str("。页面弹出了 JavaScript 对话框");
                        }
                        stopped_reason = Some(BrowserStopReason::Dialog);
                        completed = index + 1 == req.actions.len();
                        break;
                    }
                }
                Err(err) => {
                    completed = false;
                    steps.push(BrowserStepResult {
                        index,
                        action_kind: action.kind_name().to_owned(),
                        ok: false,
                        summary: err,
                        snapshot: None,
                        screenshot_base64: None,
                        diagnostics_delta: self.cdp.drain_diagnostics_delta(),
                        awaiting_human: false,
                    });
                    break;
                }
            }
        }

        self.emit_highlight(None, None);
        let dialog = self.cdp.dialog().map(|d| {
            let message = if self
                .local_chrome_origin
                .as_ref()
                .is_some_and(|origin| Self::require_chrome_origin(origin, &d.url).is_err())
            {
                "此对话框来自其他站点，请由用户处理".to_owned()
            } else {
                d.message
            };
            BrowserDialogSummary {
                kind: d.kind,
                message,
            }
        });
        BrowserBatchReport {
            stopped_reason,
            dialog,
            tab_id: req.tab_id,
            completed,
            awaiting_human,
            steps,
        }
    }

    async fn execute_step(
        &self,
        index: usize,
        action: &BrowserAction,
        req: &BrowserBatchRequest,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<BrowserStepResult, String> {
        if self.cdp.dialog_open()
            && !matches!(
                action,
                BrowserAction::Dialog { .. } | BrowserAction::RequestHuman { .. }
            )
        {
            return Err("JavaScript 对话框正在等待回应，请使用 dialog 或交由用户处理".into());
        }
        if let Some(origin) = &self.local_chrome_origin {
            if matches!(action, BrowserAction::Eval { .. }) {
                return Err("本机 Chrome 标签页只支持 Browser Use 内置动作".to_owned());
            }
            // A modal may suspend Page.getFrameTree. Dialog replies are bound to
            // the originating CDP session and the origin on its opening event.
            if !matches!(
                action,
                BrowserAction::Dialog { .. } | BrowserAction::RequestHuman { .. }
            ) {
                self.document().await?;
            }
            if let BrowserAction::Navigate { url } = action {
                Self::require_chrome_origin(origin, url)?;
            }
        }
        if let Some(reason) = self.sensitive_action(action, req).await? {
            self.cdp.invalidate_observations();
            return Ok(BrowserStepResult {
                index,
                action_kind: action.kind_name().into(),
                ok: true,
                summary: format!("已暂停，{reason}，请由用户处理后明确交还"),
                snapshot: None,
                screenshot_base64: None,
                diagnostics_delta: self.cdp.drain_diagnostics_delta(),
                awaiting_human: true,
            });
        }
        let mut snapshot_out = None;
        let mut screenshot_out = None;
        let mut awaiting_human = false;

        let summary = match action {
            BrowserAction::Navigate { url } => {
                match self.policy.evaluate_url(url).map_err(|e| e.to_string())? {
                    SiteAccessDecision::Deny { reason } => return Err(reason),
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        let decision = approval
                            .request_approval(BrowserApprovalPrompt {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                tab_id: req.tab_id.clone(),
                                action_kind: action.kind_name().to_owned(),
                                reason,
                            })
                            .await?;
                        if decision == BrowserApprovalOutcome::Deny {
                            return Err("用户拒绝访问该站点".to_owned());
                        }
                        if self.local_chrome_origin.is_some() {
                            self.document().await?;
                        }
                    }
                    SiteAccessDecision::Allow => {}
                }
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call("Page.navigate", json!({ "url": url }))
                    .await
                    .map_err(|e| e.to_string())?;
                *self.current_url.lock().await = url.clone();
                self.wait_for_navigation_settled(url).await;
                format!("navigated to {url}")
            }
            BrowserAction::Snapshot {
                max_bytes,
                interactive_only,
                max_depth,
            } => {
                self.cdp
                    .call("Page.enable", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                let document = self.document().await?;
                drop(self.cdp.call("Accessibility.enable", json!({})).await);
                let raw = self
                    .cdp
                    .call("Accessibility.getFullAXTree", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                let (controls, limited) = self.dom_controls(&document).await;
                self.require_document(&document).await?;
                let title = self.current_title.lock().await.clone();
                let pruned = prune_with_options(
                    &raw,
                    document.url.clone(),
                    title,
                    *max_bytes,
                    &controls,
                    limited,
                    SnapshotFilterOpts {
                        interactive_only: *interactive_only,
                        max_depth: max_depth.unwrap_or(12),
                    },
                );
                let label_controls = controls
                    .iter()
                    .filter_map(|c| Some((c.target, c.checkbox?)))
                    .collect();
                let count = pruned.nodes.len();
                *self.last_snapshot.lock().await = Some(ObservedPage {
                    run_id: req.run_id.clone(),
                    thread_id: req.thread_id.clone(),
                    document,
                    snapshot: pruned.clone(),
                    label_controls,
                });
                snapshot_out = Some(pruned);
                format!("captured pruned ARIA snapshot ({count} nodes)")
            }
            BrowserAction::GoBack | BrowserAction::GoForward => {
                let want_back = matches!(action, BrowserAction::GoBack);
                let hist = self
                    .cdp
                    .call("Page.getNavigationHistory", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                let idx = hist["currentIndex"].as_i64().unwrap_or(0);
                let entries = hist["entries"]
                    .as_array()
                    .ok_or_else(|| "浏览器未返回历史记录".to_owned())?;
                let target_idx = if want_back { idx - 1 } else { idx + 1 };
                if target_idx < 0 || target_idx as usize >= entries.len() {
                    return Err(if want_back {
                        "当前页面无法后退".into()
                    } else {
                        "当前页面无法前进".into()
                    });
                }
                let entry_id = entries[target_idx as usize]["id"]
                    .as_i64()
                    .ok_or_else(|| "历史记录条目缺少 ID".to_owned())?;
                let entry_url = entries[target_idx as usize]["url"]
                    .as_str()
                    .unwrap_or("about:blank");
                if let Some(origin) = &self.local_chrome_origin {
                    Self::require_chrome_origin(origin, entry_url)?;
                }
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call("Page.navigateToHistoryEntry", json!({ "entryId": entry_id }))
                    .await
                    .map_err(|e| e.to_string())?;
                if want_back {
                    "已后退一页".into()
                } else {
                    "已前进一页".into()
                }
            }
            BrowserAction::Reload => {
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call("Page.reload", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                "已重新加载当前页面".into()
            }
            BrowserAction::Screenshot { full_page } => {
                let document = if self.local_chrome_origin.is_some() {
                    Some(self.document().await?)
                } else {
                    None
                };
                let res = self
                    .cdp
                    .call(
                        "Page.captureScreenshot",
                        json!({ "format": "png", "captureBeyondViewport": full_page }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(document) = document {
                    self.require_document(&document).await?;
                }
                let b64 = res
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Page.captureScreenshot missing `data` field".to_owned())?
                    .to_owned();
                let approx_len = b64.len();
                screenshot_out = Some(b64);
                format!("captured screenshot ({approx_len} base64 chars)")
            }
            BrowserAction::Click {
                ref_id,
                coordinate,
                pointer,
            } => {
                let point = if let Some(reference) = ref_id {
                    self.pointer_target(reference, req).await?
                } else if let Some([x, y]) = coordinate {
                    if !x.is_finite() || !y.is_finite() {
                        return Err("无效的浏览器坐标".into());
                    }
                    self.emit_highlight(
                        Some([
                            (*x as f32 - 14.).max(0.),
                            (*y as f32 - 14.).max(0.),
                            28.,
                            28.,
                        ]),
                        Some("Click".into()),
                    );
                    (*x, *y)
                } else {
                    return Err("browser_click requires either `ref_id` or `coordinate`".into());
                };
                self.mouse_click(point, 1, pointer).await?;
                format!("clicked ({:.1}, {:.1})", point.0, point.1)
            }
            BrowserAction::DoubleClick { ref_id, pointer } => {
                let point = self.pointer_target(ref_id, req).await?;
                self.mouse_click(point, 1, pointer).await?;
                if !self.cdp.dialog_open() {
                    let again = self.pointer_target(ref_id, req).await?;
                    if again != point {
                        return Err("双击期间目标移动，请重新观察".into());
                    }
                    self.mouse_click(again, 2, pointer).await?;
                }
                format!("双击 {ref_id}")
            }
            BrowserAction::TripleClick {
                ref_id,
                coordinate,
                pointer,
            } => {
                let point = if let Some(reference) = ref_id {
                    self.pointer_target(reference, req).await?
                } else if let Some([x, y]) = coordinate {
                    if !x.is_finite() || !y.is_finite() {
                        return Err("无效的浏览器坐标".into());
                    }
                    (*x, *y)
                } else {
                    return Err("triple_click requires either `ref_id` or `coordinate`".into());
                };
                for c in 1..=3 {
                    self.mouse_click(point, c, pointer).await?;
                    if self.cdp.dialog_open() {
                        break;
                    }
                }
                format!("三击 ({:.1}, {:.1})", point.0, point.1)
            }
            BrowserAction::Drag { start, end } => {
                if !start[0].is_finite()
                    || !start[1].is_finite()
                    || !end[0].is_finite()
                    || !end[1].is_finite()
                {
                    return Err("拖拽坐标必须为有限数值".into());
                }
                self.cdp
                    .input(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseMoved","x":start[0],"y":start[1],"button":"none"}),
                    )
                    .await?;
                self.cdp
                    .input(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mousePressed","x":start[0],"y":start[1],"button":"left","buttons":1,"clickCount":1}),
                    )
                    .await?;
                for i in 1..=6 {
                    let t = f64::from(i) / 6.0;
                    let x = start[0] + (end[0] - start[0]) * t;
                    let y = start[1] + (end[1] - start[1]) * t;
                    if self
                        .cdp
                        .input(
                            "Input.dispatchMouseEvent",
                            json!({"type":"mouseMoved","x":x,"y":y,"button":"left","buttons":1}),
                        )
                        .await?
                        .is_none()
                    {
                        break;
                    }
                }
                if !self.cdp.dialog_open() {
                    drop(
                        self.cdp
                            .input(
                                "Input.dispatchMouseEvent",
                                json!({"type":"mouseReleased","x":end[0],"y":end[1],"button":"left","buttons":0,"clickCount":1}),
                            )
                            .await,
                    );
                }
                format!(
                    "拖拽 ({:.1}, {:.1}) -> ({:.1}, {:.1})",
                    start[0], start[1], end[0], end[1]
                )
            }
            BrowserAction::Hover { ref_id } => {
                let (x, y) = self.pointer_target(ref_id, req).await?;
                self.cdp
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({"type":"mouseMoved","x":x,"y":y,"button":"none"}),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("悬停于 {ref_id}")
            }
            BrowserAction::Select { ref_id, value } => {
                self.set_form_control(ref_id, value, true, req).await?;
                format!("已选择 {ref_id} 的选项")
            }
            BrowserAction::Fill { ref_id, text } => {
                self.set_form_control(ref_id, text, false, req).await?;
                format!("已填写 {ref_id}")
            }
            BrowserAction::Wait {
                text,
                selector,
                duration_ms,
                timeout_ms,
            } => {
                self.wait_for_page(
                    text.as_deref(),
                    selector.as_deref(),
                    *duration_ms,
                    *timeout_ms,
                )
                .await?
            }
            BrowserAction::Dialog {
                accept,
                prompt_text,
            } => {
                self.respond_to_dialog(*accept, prompt_text.as_deref())
                    .await?
            }
            BrowserAction::Type {
                ref_id,
                text,
                press_enter,
            } => {
                if let Some(ref_str) = ref_id.as_deref().filter(|s| !s.trim().is_empty()) {
                    let ResolvedRef {
                        id: dom_id,
                        document,
                        ..
                    } = self.resolve_ref(ref_str, req).await?;
                    if let Ok(bm) = self
                        .cdp
                        .call("DOM.getBoxModel", json!({ "backendNodeId": dom_id }))
                        .await
                        && let Some(rect) = extract_quad_rect(&bm)
                    {
                        self.emit_highlight(Some(rect), Some(format!("Type {ref_str}")));
                    }
                    self.require_document(&document).await?;
                    self.cdp
                        .call("DOM.focus", json!({ "backendNodeId": dom_id }))
                        .await
                        .map_err(|e| e.to_string())?;
                }
                self.cdp
                    .input("Input.insertText", json!({ "text": text }))
                    .await
                    .map_err(|e| e.to_string())?;
                if *press_enter {
                    self.dispatch_key(&KeyStroke::parse("Enter", &[])?).await?;
                }
                match ref_id.as_deref().filter(|s| !s.is_empty()) {
                    Some(r) => format!("typed into {r}"),
                    None => "typed into focused element".into(),
                }
            }
            BrowserAction::PressKey { key, modifiers } => {
                self.dispatch_key(&KeyStroke::parse(key, modifiers)?)
                    .await?;
                format!("pressed key `{key}`")
            }
            BrowserAction::Scroll {
                ref_id,
                coordinate,
                delta_x,
                delta_y,
            } => {
                if delta_x.is_none() && delta_y.is_none() {
                    return Err("滚动需要 delta_x 或 delta_y".into());
                }
                let (dx, dy) = (delta_x.unwrap_or_default(), delta_y.unwrap_or_default());
                if !dx.is_finite() || !dy.is_finite() {
                    return Err("滚动距离必须为有限数值".into());
                }
                let (x, y) = match ref_id {
                    Some(reference) => self.pointer_target(reference, req).await?,
                    None => match coordinate {
                        Some([cx, cy]) if cx.is_finite() && cy.is_finite() => (*cx, *cy),
                        Some(_) => return Err("滚动坐标必须为有限数值".into()),
                        None => (100.0, 100.0),
                    },
                };
                self.cdp
                    .input(
                        "Input.dispatchMouseEvent",
                        json!({
                            "type":"mouseWheel","x":x,"y":y,"deltaX":dx,"deltaY":dy
                        }),
                    )
                    .await?;
                format!("scrolled ({dx}, {dy}) at ({x}, {y})")
            }
            BrowserAction::ScrollTo { ref_id } => {
                let target = self.resolve_ref(ref_id, req).await?;
                self.cdp
                    .call(
                        "DOM.scrollIntoViewIfNeeded",
                        json!({ "backendNodeId": target.id }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("已将 {ref_id} 滚动至可视区域")
            }
            BrowserAction::UploadFile {
                ref_id,
                paths,
                workspace_root,
            } => {
                if paths.is_empty() {
                    return Err("upload_file 需要至少一个本地文件路径".into());
                }
                let root = workspace_root
                    .as_deref()
                    .map(std::path::PathBuf::from)
                    .or_else(|| std::env::current_dir().ok())
                    .ok_or_else(|| "无法解析上传安全根目录".to_owned())?;
                let mut validated = Vec::with_capacity(paths.len());
                for p in paths {
                    let canonical = SitePolicy::validate_upload_path(std::path::Path::new(p), &root)
                        .map_err(|e| e.to_string())?;
                    validated.push(canonical.to_string_lossy().into_owned());
                }
                let decision = approval
                    .request_approval(BrowserApprovalPrompt {
                        thread_id: req.thread_id.clone(),
                        run_id: req.run_id.clone(),
                        tab_id: req.tab_id.clone(),
                        action_kind: action.kind_name().to_owned(),
                        reason: format!("向网页上传 {} 个本地文件需要确认", validated.len()),
                    })
                    .await?;
                if decision == BrowserApprovalOutcome::Deny {
                    return Err("用户拒绝了网页文件上传".into());
                }
                let target = self.resolve_ref(ref_id, req).await?;
                self.cdp
                    .call(
                        "DOM.setFileInputFiles",
                        json!({
                            "backendNodeId": target.id,
                            "files": validated,
                        }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("已向 {ref_id} 设置 {} 个上传文件", validated.len())
            }
            BrowserAction::Eval { expression } => {
                let decision = approval
                    .request_approval(BrowserApprovalPrompt {
                        thread_id: req.thread_id.clone(),
                        run_id: req.run_id.clone(),
                        tab_id: req.tab_id.clone(),
                        action_kind: action.kind_name().to_owned(),
                        reason: "在页面内执行自定义 JS 表达式需要确认".to_owned(),
                    })
                    .await?;
                if decision == BrowserApprovalOutcome::Deny {
                    return Err("用户拒绝了 browser_eval 执行".to_owned());
                }
                let res = self
                    .cdp
                    .call(
                        "Runtime.evaluate",
                        json!({
                            "expression": expression,
                            "returnByValue": true,
                            "awaitPromise": true,
                        }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(exc) = res.get("exceptionDetails") {
                    let msg = exc
                        .get("exception")
                        .and_then(|e| e.get("description"))
                        .and_then(Value::as_str)
                        .or_else(|| exc.get("text").and_then(Value::as_str))
                        .unwrap_or("JS evaluation threw an exception");
                    return Err(format!("JS 执行异常：{msg}"));
                }
                serde_json::to_string(&res).unwrap_or_else(|_| "evaluated".to_owned())
            }
            BrowserAction::RequestHuman { reason } => {
                awaiting_human = true;
                format!("已暂停并请求人工接管：{reason}")
            }
        };

        Ok(BrowserStepResult {
            index,
            action_kind: action.kind_name().to_owned(),
            ok: true,
            summary,
            snapshot: snapshot_out,
            screenshot_base64: screenshot_out,
            diagnostics_delta: self.cdp.drain_diagnostics_delta(),
            awaiting_human,
        })
    }

    fn require_chrome_origin(origin: &Origin, url: &str) -> Result<(), String> {
        if Url::parse(url)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.origin() == *origin)
        {
            Ok(())
        } else {
            Err("当前页面已离开授权的站点范围，请重新选择 Chrome 标签页".to_owned())
        }
    }

    async fn wait_for_navigation_settled(&self, target_url: &str) {
        let want_non_blank = !target_url.eq_ignore_ascii_case("about:blank");
        for _ in 0..60 {
            let Ok(eval) = self
                .cdp
                .call(
                    "Runtime.evaluate",
                    json!({
                        "expression": "JSON.stringify({ready: document.readyState, href: location.href, title: document.title})",
                        "returnByValue": true
                    }),
                )
                .await
            else {
                break;
            };
            let Some(raw_str) = eval
                .get("result")
                .and_then(|r| r.get("value"))
                .and_then(Value::as_str)
            else {
                // Mock/synthetic transport without JS evaluation: no wait needed.
                break;
            };
            if let Ok(state) = serde_json::from_str::<Value>(raw_str) {
                let ready = state.get("ready").and_then(Value::as_str).unwrap_or("");
                let href = state.get("href").and_then(Value::as_str).unwrap_or("");
                if let Some(title) = state.get("title").and_then(Value::as_str) {
                    *self.current_title.lock().await = title.to_owned();
                }
                if !href.is_empty() && href != "about:blank" {
                    *self.current_url.lock().await = href.to_owned();
                }
                let non_blank_ok = !want_non_blank || (!href.is_empty() && href != "about:blank");
                if non_blank_ok && matches!(ready, "complete" | "interactive") {
                    break;
                }
            } else {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    async fn read_main_document(&self) -> Result<DocumentVersion, String> {
        let tree = self
            .cdp
            .call("Page.getFrameTree", json!({}))
            .await
            .map_err(|error| format!("无法核实浏览器文档身份：{error}"))?;
        let frame = &tree["frameTree"]["frame"];
        let field = |name: &str| {
            frame[name]
                .as_str()
                .filter(|value| !value.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| "CDP 未返回完整的浏览器文档身份".to_owned())
        };
        let mut url = field("url")?;
        if let Some(fragment) = frame["urlFragment"]
            .as_str()
            .filter(|fragment| !fragment.is_empty())
        {
            url.push_str(fragment);
        }
        if let Some(origin) = &self.local_chrome_origin {
            Self::require_chrome_origin(origin, &url)?;
        }
        let frame_id = field("id")?;
        self.cdp.remember_main_frame(&frame_id);
        Ok(DocumentVersion {
            frame_id,
            loader_id: field("loaderId")?,
            url,
            epoch: self.cdp.document_epoch(),
        })
    }

    async fn document(&self) -> Result<DocumentVersion, String> {
        let epoch = self.cdp.document_epoch();
        let document = self.read_main_document().await?;
        if epoch != document.epoch {
            return Err("浏览器文档正在变化，请重新获取快照".into());
        }
        Ok(document)
    }

    async fn batch_document(&self) -> Result<BatchDocument, String> {
        // A modal can suspend Page.getFrameTree. Its opening session already
        // monitors Page events, so its decision can still start a guarded batch.
        let document = if self.cdp.dialog_open() {
            None
        } else {
            self.cdp
                .call("Page.enable", json!({}))
                .await
                .map_err(|e| e.to_string())?;
            Some(self.read_main_document().await?)
        };
        Ok(BatchDocument {
            revision: self.cdp.navigation_revision(),
            document,
        })
    }

    async fn batch_document_changed(&self, baseline: &BatchDocument) -> Result<bool, String> {
        if self.cdp.main_frame_navigated_since(baseline.revision).await {
            return Ok(true);
        }
        if self.cdp.dialog_open() {
            return Ok(false);
        }
        // Fence the preceding input with a CDP round trip. The loader identifies
        // same-URL reloads, and the event counter catches redirects and a route
        // change that returns to the original URL before this response arrives.
        let current = self.read_main_document().await;
        if self.cdp.main_frame_navigated_since(baseline.revision).await {
            return Ok(true);
        }
        let current = current?;
        Ok(baseline.document.as_ref().is_some_and(|start| {
            start.frame_id != current.frame_id
                || start.loader_id != current.loader_id
                || start.url != current.url
        }))
    }

    async fn require_document(&self, expected: &DocumentVersion) -> Result<(), String> {
        if self.document().await? != *expected {
            return Err("浏览器文档已变化，元素引用已过期，请重新获取快照".to_owned());
        }
        Ok(())
    }

    async fn resolve_ref(
        &self,
        ref_id: &str,
        req: &BrowserBatchRequest,
    ) -> Result<ResolvedRef, String> {
        let target = {
            let snapshot = self.last_snapshot.lock().await;
            let seen = snapshot
                .as_ref()
                .ok_or_else(|| "请先执行 browser_snapshot 获取当前元素引用".to_owned())?;
            if seen.thread_id != req.thread_id {
                return Err("浏览器元素引用不属于当前会话，请重新获取快照".into());
            }
            let node = seen
                .snapshot
                .nodes
                .iter()
                .find(|n| n.ref_id == ref_id)
                .ok_or_else(|| format!("元素引用 `{ref_id}` 已过期或不可操作，请重新获取快照"))?;
            let id = node
                .backend_dom_node_id
                .ok_or("该引用未关联可操作的 DOM 元素")?;
            ResolvedRef {
                id,
                document: seen.document.clone(),
                source: node.source,
                checkbox: seen.label_controls.get(&id).copied(),
            }
        };
        self.require_document(&target.document).await?;
        Ok(target)
    }

    async fn pointer_target(
        &self,
        r: &str,
        req: &BrowserBatchRequest,
    ) -> Result<(f64, f64), String> {
        let target = self.resolve_ref(r, req).await?;
        let dom_id = target.id;
        self.cdp
            .call(
                "DOM.scrollIntoViewIfNeeded",
                json!({"backendNodeId":dom_id}),
            )
            .await
            .map_err(|e| e.to_string())?;
        let box_model = self
            .cdp
            .call("DOM.getBoxModel", json!({"backendNodeId":dom_id}))
            .await
            .map_err(|e| e.to_string())?;
        if let Some(rect) = extract_quad_rect(&box_model) {
            self.emit_highlight(Some(rect), Some(r.to_owned()));
        }
        let center =
            extract_quad_center(&box_model).ok_or_else(|| format!("元素 {r} 没有可见边界"))?;
        self.checked_click_point(r, &target, center).await
    }

    async fn checked_click_point(
        &self,
        reference: &str,
        target: &ResolvedRef,
        (x, y): (f64, f64),
    ) -> Result<(f64, f64), String> {
        let unavailable = |detail| {
            format!(
                "无法确认元素引用 `{reference}` 的点击命中，未投递鼠标事件，请重新观察。{detail}"
            )
        };
        let metrics = self
            .cdp
            .call("Page.getLayoutMetrics", json!({}))
            .await
            .map_err(|error| unavailable(error.to_string()))?;
        let viewport = &metrics["cssVisualViewport"];
        let dimension = |name: &str| {
            viewport[name]
                .as_f64()
                .filter(|number| number.is_finite())
                .ok_or_else(|| unavailable("CDP 未返回 CSS 视口几何信息".to_owned()))
        };
        let page_x = dimension("pageX")?;
        let page_y = dimension("pageY")?;
        let width = dimension("clientWidth")?;
        let height = dimension("clientHeight")?;
        // The hit-test takes integer document CSS pixels. Dispatch that same point relative to the visual viewport.
        let hit_x = (x + page_x).round();
        let hit_y = (y + page_y).round();
        let point = (hit_x - page_x, hit_y - page_y);
        if !(0.0..width).contains(&point.0)
            || !(0.0..height).contains(&point.1)
            || hit_x.abs() > f64::from(i32::MAX)
            || hit_y.abs() > f64::from(i32::MAX)
        {
            return Err(unavailable("点击点不在可见视口内".to_owned()));
        }
        let hit = self
            .cdp
            .call(
                "DOM.getNodeForLocation",
                json!({ "x": hit_x as i32, "y": hit_y as i32 }),
            )
            .await
            .map_err(|error| unavailable(error.to_string()))?;
        let hit_id = hit["backendNodeId"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or_else(|| unavailable("该位置没有可验证的 DOM 节点".to_owned()))?;
        if hit_id != target.id || target.source != BrowserNodeSource::Ax {
            let hit_frame = hit["frameId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .ok_or_else(|| unavailable("CDP 未返回命中节点所属的框架".to_owned()))?;
            if !self
                .valid_pointer_hit(target, hit_id, hit_frame)
                .await
                .map_err(unavailable)?
            {
                return Err(format!(
                    "元素引用 `{reference}` 的点击点被其他元素遮挡或控件已变化，未投递鼠标事件，请重新观察"
                ));
            }
        }
        self.require_document(&target.document).await?;
        Ok(point)
    }

    async fn valid_pointer_hit(
        &self,
        target: &ResolvedRef,
        hit: i64,
        frame: &str,
    ) -> Result<bool, String> {
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": frame, "worldName": "pigcode-hit-test" }),
            )
            .await
            .map_err(|error| error.to_string())?;
        let context = world["executionContextId"]
            .as_i64()
            .ok_or_else(|| "CDP 未返回命中校验的上下文".to_owned())?;
        const GROUP: &str = "pigcode-hit-test";
        let resolve =
            |id| async move {
                let node = self.cdp.call("DOM.resolveNode", json!({
                "backendNodeId": id, "executionContextId": context, "objectGroup": GROUP,
            })).await.map_err(|error| error.to_string())?;
                node["object"]["objectId"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| "CDP 未解析出可校验的 DOM 节点".to_owned())
            };
        let result = async {
            let element = resolve(target.id).await?;
            let hit = resolve(hit).await?;
            let control=match target.checkbox {
                Some(id)=>json!({"objectId":resolve(id).await?}),None=>json!({"value":null})
            };
            let answer = self.cdp.call("Runtime.callFunctionOn", json!({
                "objectId": element,
                "arguments": [{"objectId":hit},control,{"value":target.source!=BrowserNodeSource::Ax}],
                "functionDeclaration": include_str!("runner/verify_pointer_hit.js"),
                "returnByValue": true,
            })).await.map_err(|error| error.to_string())?;
            answer["result"]["value"].as_bool()
                .ok_or_else(|| "CDP 未确认命中节点与目标的关系".to_owned())
        }.await;
        drop(
            self.cdp
                .call(
                    "Runtime.releaseObjectGroup",
                    json!({ "objectGroup": GROUP }),
                )
                .await,
        );
        result
    }
}

fn extract_quad_rect(box_model: &Value) -> Option<[f32; 4]> {
    let quad = box_model.get("model")?.get("content")?.as_array()?;
    if quad.len() < 8 {
        return None;
    }
    let xs = [
        quad[0].as_f64()?,
        quad[2].as_f64()?,
        quad[4].as_f64()?,
        quad[6].as_f64()?,
    ];
    let ys = [
        quad[1].as_f64()?,
        quad[3].as_f64()?,
        quad[5].as_f64()?,
        quad[7].as_f64()?,
    ];
    let min_x = xs.into_iter().fold(f64::INFINITY, f64::min);
    let max_x = xs.into_iter().fold(f64::NEG_INFINITY, f64::max);
    let min_y = ys.into_iter().fold(f64::INFINITY, f64::min);
    let max_y = ys.into_iter().fold(f64::NEG_INFINITY, f64::max);
    Some([
        min_x.max(0.0) as f32,
        min_y.max(0.0) as f32,
        (max_x - min_x).max(4.0) as f32,
        (max_y - min_y).max(4.0) as f32,
    ])
}

fn extract_quad_center(box_model: &Value) -> Option<(f64, f64)> {
    let quad = box_model.get("model")?.get("content")?.as_array()?;
    if quad.len() < 8 {
        return None;
    }
    let xs = [
        quad[0].as_f64()?,
        quad[2].as_f64()?,
        quad[4].as_f64()?,
        quad[6].as_f64()?,
    ];
    let ys = [
        quad[1].as_f64()?,
        quad[3].as_f64()?,
        quad[5].as_f64()?,
        quad[7].as_f64()?,
    ];
    Some((xs.iter().sum::<f64>() / 4.0, ys.iter().sum::<f64>() / 4.0))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex as StdMutex;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use super::*;
    use crate::cdp::CdpTransport;

    struct MockBrowserCdp {
        session: StdMutex<Option<Arc<CdpSession>>>,
        document: AtomicUsize,
        obscured: AtomicBool,
        sensitive: AtomicBool,
        clicks: AtomicUsize,
        mouse_events: StdMutex<Vec<Value>>,
        release_event: StdMutex<Option<(&'static str, Value)>>,
    }

    impl CdpTransport for MockBrowserCdp {
        fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String> {
            let v: Value = serde_json::from_slice(utf8_json).map_err(|e| e.to_string())?;
            let id = v["id"].as_i64().unwrap() as i32;
            let method = v["method"].as_str().unwrap_or("");
            let sess = self.session.lock().unwrap().clone().unwrap();
            match method {
                "Runtime.evaluate" if v["params"]["expression"] == "document" => sess.handle_method_result(id,true,json!({"result":{"objectId":"fixture-document"}})),
                "DOMDebugger.getEventListeners" => sess.handle_method_result(id,true,json!({"listeners":[]})),
                "Runtime.callFunctionOn" if v["params"]["serializationOptions"]["serialization"] == "deep" =>
                    sess.handle_method_result(id,true,json!({"result":{"deepSerializedValue":{"type":"array","value":[{"type":"boolean","value":false}]}}})),
                "Page.navigate" => {
                    self.document.fetch_add(1, Ordering::SeqCst);
                    sess.handle_method_result(id, true, json!({ "frameId": "f1" }));
                }
                "Page.getFrameTree" => sess.handle_method_result(id, true, json!({
                    "frameTree": { "frame": { "id": "f1",
                        "loaderId": self.document.load(Ordering::SeqCst).to_string(),
                        "url": "http://localhost:3000/" } }
                })),
                "Page.getLayoutMetrics" => sess.handle_method_result(id, true, json!({
                    "cssVisualViewport": { "pageX": 100, "pageY": 200, "clientWidth": 1280, "clientHeight": 800 }
                })),
                "DOM.getNodeForLocation" => {
                    assert_eq!((v["params"]["x"].as_i64(), v["params"]["y"].as_i64()), (Some(160), Some(240)));
                    let hit = if self.obscured.load(Ordering::SeqCst) { 78 } else { 77 };
                    sess.handle_method_result(id, true, json!({ "backendNodeId": hit, "frameId": "f1" }));
                }
                "Page.createIsolatedWorld" => sess.handle_method_result(id, true, json!({ "executionContextId": 12 })),
                "DOM.resolveNode" => sess.handle_method_result(id, true, json!({
                    "object": { "objectId": v["params"]["backendNodeId"].to_string() },
                })),
                "Runtime.callFunctionOn" => {
                    let info=v["params"]["functionDeclaration"].as_str().is_some_and(|s|s.contains("one-time-code"));
                    let value=if info {json!({"label":"Submit","password":self.sensitive.load(Ordering::SeqCst)})}else{json!(false)};
                    sess.handle_method_result(id,true,json!({"result":{"value":value}}));
                }
                "Accessibility.getFullAXTree" => sess.handle_method_result(
                    id,
                    true,
                    json!({
                        "nodes": [
                            { "nodeId": "1", "role": { "value": "button" }, "name": { "value": "Submit" }, "backendDOMNodeId": 77 }
                        ]
                    }),
                ),
                "DOM.scrollIntoViewIfNeeded" => sess.handle_method_result(id, true, json!({})),
                "DOM.getBoxModel" => sess.handle_method_result(
                    id,
                    true,
                    json!({ "model": { "content": [10.0, 20.0, 110.0, 20.0, 110.0, 60.0, 10.0, 60.0] } }),
                ),
                "Input.dispatchMouseEvent" => {
                    self.mouse_events.lock().unwrap().push(v["params"].clone());
                    if v["params"]["type"] == "mouseReleased" {
                        if let Some((method,params))=self.release_event.lock().unwrap().take(){sess.handle_event(method,params);}
                        self.clicks.fetch_add(1, Ordering::SeqCst);
                        sess.handle_event(
                            "Runtime.consoleAPICalled",
                            json!({ "type": "error", "args": [{ "value": "POST /submit 422" }] }),
                        );
                    }
                    sess.handle_method_result(id, true, json!({}));
                }
                _ => sess.handle_method_result(id, true, json!({})),
            }
            Ok(())
        }
    }

    struct AllowAll;
    impl BrowserApprovalGate for AllowAll {
        fn request_approval<'a>(
            &'a self,
            _prompt: BrowserApprovalPrompt,
        ) -> BoxFuture<'a, Result<BrowserApprovalOutcome, String>> {
            Box::pin(async { Ok(BrowserApprovalOutcome::Allow) })
        }
    }

    fn fixture_runner() -> (BrowserRunner, Arc<MockBrowserCdp>) {
        let transport = Arc::new(MockBrowserCdp {
            session: StdMutex::new(None),
            document: AtomicUsize::new(0),
            obscured: AtomicBool::new(false),
            sensitive: AtomicBool::new(false),
            clicks: AtomicUsize::new(0),
            mouse_events: StdMutex::default(),
            release_event: StdMutex::default(),
        });
        let session = Arc::new(CdpSession::new(transport.clone()));
        *transport.session.lock().unwrap() = Some(session.clone());
        (
            BrowserRunner::new(session, SitePolicy::default(), Arc::new(AllowAll)),
            transport,
        )
    }

    fn fixture_batch(actions: Vec<BrowserAction>) -> BrowserBatchRequest {
        BrowserBatchRequest {
            thread_id: "th_1".to_owned(),
            run_id: "run_1".to_owned(),
            tab_id: "tab_1".to_owned(),
            stop_on_navigation: true,
            actions,
        }
    }

    async fn fixture_ref(runner: &BrowserRunner) -> String {
        let report = runner
            .run_batch(fixture_batch(vec![BrowserAction::Snapshot {
                max_bytes: DEFAULT_MAX_AX_BYTES,
                interactive_only: false,
                max_depth: None,
            }]))
            .await;
        report.steps[0].snapshot.as_ref().expect("snapshot").nodes[0]
            .ref_id
            .clone()
    }

    #[tokio::test]
    async fn batch_navigate_snapshot_click_surfaces_console_error_delta_and_pauses_on_human_handoff()
     {
        let (runner, _) = fixture_runner();
        let navigation = runner
            .run_batch(fixture_batch(vec![BrowserAction::Navigate {
                url: "http://localhost:3000".to_owned(),
            }]))
            .await;
        assert!(navigation.completed);
        let reference = fixture_ref(&runner).await;
        let report = runner
            .run_batch(fixture_batch(vec![
                BrowserAction::Click {
                    pointer: Default::default(),
                    ref_id: Some(reference),
                    coordinate: None,
                },
                BrowserAction::RequestHuman {
                    reason: "请完成 2FA 验证".to_owned(),
                },
                BrowserAction::Navigate {
                    url: "http://localhost:3000/after".to_owned(),
                },
            ]))
            .await;

        assert!(report.completed);
        assert!(report.awaiting_human);
        // Stopped right after RequestHuman.
        assert_eq!(report.steps.len(), 2);
        assert_eq!(report.steps[0].diagnostics_delta.console_errors.len(), 1);
        assert!(
            report.steps[0].diagnostics_delta.console_errors[0]
                .message
                .contains("422")
        );
    }

    #[tokio::test]
    async fn double_click_rechecks_hits_and_sensitive_controls_stop_the_batch() {
        let (runner, mock) = fixture_runner();
        let reference = fixture_ref(&runner).await;
        let double = BrowserAction::DoubleClick {
            pointer: Default::default(),
            ref_id: reference.clone(),
        };
        let report = runner.run_batch(fixture_batch(vec![double.clone()])).await;
        assert!(report.completed);
        assert_eq!(mock.clicks.load(Ordering::SeqCst), 2);
        mock.obscured.store(true, Ordering::SeqCst);
        for action in [
            double,
            BrowserAction::Hover {
                ref_id: reference.clone(),
            },
            BrowserAction::Select {
                ref_id: reference.clone(),
                value: "option".into(),
            },
        ] {
            let report = runner.run_batch(fixture_batch(vec![action])).await;
            assert!(!report.completed && !report.awaiting_human);
        }
        mock.obscured.store(false, Ordering::SeqCst);
        mock.sensitive.store(true, Ordering::SeqCst);
        let click = BrowserAction::Click {
            pointer: Default::default(),
            ref_id: Some(reference),
            coordinate: None,
        };
        let held = runner
            .run_batch(fixture_batch(vec![click.clone(), click]))
            .await;
        assert!(held.awaiting_human && !held.completed);
        assert_eq!(held.steps.len(), 1);
        assert_eq!(mock.clicks.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn clicks_preserve_buttons_modifiers_and_click_counts() {
        let (runner, mock) = fixture_runner();
        let reference = fixture_ref(&runner).await;
        let actions=serde_json::from_value(json!([
            {"action":"click","ref_id":reference,"button":"right","modifiers":["Alt","Control","Meta","Shift","Shift"]},
            {"action":"dblclick","ref_id":reference,"button":"middle","modifiers":["Shift"]},
            {"action":"click","ref_id":reference}
        ])).unwrap();
        assert!(runner.run_batch(fixture_batch(actions)).await.completed);
        let events = mock.mouse_events.lock().unwrap();
        assert_eq!(events.len(), 8);
        for (pair, (button, buttons, modifiers, count)) in events.as_chunks::<2>().0.iter().zip([
            ("right", 2, 15, 1),
            ("middle", 4, 8, 1),
            ("middle", 4, 8, 2),
            ("left", 1, 0, 1),
        ]) {
            for (event, (kind, mask)) in pair
                .iter()
                .zip([("mousePressed", buttons), ("mouseReleased", 0)])
            {
                assert_eq!(event["type"], kind);
                assert_eq!(event["button"], button);
                assert_eq!(event["buttons"], mask);
                assert_eq!(event["modifiers"], modifiers);
                assert_eq!(event["clickCount"], count);
            }
        }
        for invalid in [
            json!({"action":"click","button":"sideways"}),
            json!({"action":"double_click","ref_id":"r","modifiers":["unknown"]}),
        ] {
            assert!(serde_json::from_value::<BrowserAction>(invalid).is_err());
        }
    }

    #[tokio::test]
    async fn reference_scroll_uses_the_hit_tested_point_and_never_falls_back_on_failure() {
        let (runner, mock) = fixture_runner();
        let current = fixture_ref(&runner).await;
        let scroll = |args| fixture_batch(vec![serde_json::from_value(args).unwrap()]);
        let sent = runner
            .run_batch(scroll(
                json!({"action":"scroll","ref":current,"deltaY":160}),
            ))
            .await;
        assert!(sent.completed, "{:?}", sent.steps);
        let event = mock.mouse_events.lock().unwrap()[0].clone();
        assert_eq!(
            event,
            json!({"type":"mouseWheel","x":60.0,"y":40.0,"deltaX":0.0,"deltaY":160.0})
        );
        let latest = fixture_ref(&runner).await;
        assert!(
            !runner
                .run_batch(scroll(
                    json!({"action":"scroll","ref_id":current,"delta_y":80})
                ))
                .await
                .completed
        );
        mock.obscured.store(true, Ordering::SeqCst);
        assert!(
            !runner
                .run_batch(scroll(
                    json!({"action":"scroll","ref_id":latest,"delta_x":-80})
                ))
                .await
                .completed
        );
        assert!(
            !runner
                .run_batch(scroll(json!({"action":"scroll","ref_id":latest})))
                .await
                .completed
        );
        assert_eq!(mock.mouse_events.lock().unwrap().len(), 1);
        let view = runner
            .run_batch(scroll(json!({"action":"scroll","delta_x":-40,"delta_y":0})))
            .await;
        assert!(view.completed);
        assert_eq!(
            mock.mouse_events.lock().unwrap()[1],
            json!({"type":"mouseWheel","x":100.0,"y":100.0,"deltaX":-40.0,"deltaY":0.0})
        );
    }

    #[tokio::test]
    async fn only_a_main_frame_navigation_stops_the_next_step() {
        let (runner, mock) = fixture_runner();
        for (method, params, stop) in [
            (
                "Page.frameNavigated",
                json!({"frame":{"id":"f1","loaderId":"next"}}),
                true,
            ),
            (
                "Page.navigatedWithinDocument",
                json!({"frameId":"f1","url":"http://localhost:3000/#details"}),
                true,
            ),
            (
                "Page.frameNavigated",
                json!({"frame":{"id":"child","parentId":"f1"}}),
                false,
            ),
            (
                "Page.navigatedWithinDocument",
                json!({"frameId":"child"}),
                false,
            ),
            (
                "Page.frameRequestedNavigation",
                json!({"frameId":"f1","disposition":"newTab"}),
                false,
            ),
        ] {
            let reference = fixture_ref(&runner).await;
            *mock.release_event.lock().unwrap() = Some((method, params));
            let actions = serde_json::from_value(
                json!([{"action":"click","ref_id":reference},{"action":"snapshot"}]),
            )
            .unwrap();
            let report = runner.run_batch(fixture_batch(actions)).await;
            assert_eq!(
                report.stopped_reason == Some(BrowserStopReason::Navigation),
                stop,
                "{method}"
            );
            assert_eq!(report.steps.len(), if stop { 1 } else { 2 });
            assert_eq!(report.completed, !stop);
        }
        let actions = vec![
            BrowserAction::Navigate {
                url: "http://localhost:3000/".into(),
            },
            BrowserAction::Snapshot {
                max_bytes: 4096,
                interactive_only: false,
                max_depth: None,
            },
        ];
        let stopped = runner.run_batch(fixture_batch(actions.clone())).await;
        assert_eq!(stopped.steps.len(), 1);
        assert_eq!(stopped.stopped_reason, Some(BrowserStopReason::Navigation));
        let mut request = fixture_batch(actions);
        request.stop_on_navigation = false;
        let followed = runner.run_batch(request).await;
        assert!(followed.completed && followed.steps[1].snapshot.is_some());
    }

    #[tokio::test]
    async fn a_pending_link_settles_before_the_next_step_even_with_explicit_continuation() {
        let (runner, mock) = fixture_runner();
        for (stop, commit) in [(true, true), (false, true), (true, false)] {
            let reference = fixture_ref(&runner).await;
            *mock.release_event.lock().unwrap() = Some((
                "Page.frameRequestedNavigation",
                json!({"frameId":"f1","disposition":"currentTab"}),
            ));
            let actions = serde_json::from_value(json!([
                {"action":"click","ref_id":reference}, {"action":"snapshot"}
            ]))
            .unwrap();
            let mut batch = fixture_batch(actions);
            batch.stop_on_navigation = stop;
            let run = runner.run_batch(batch);
            tokio::pin!(run);
            let pending = async {
                while !runner.cdp.main_frame_navigation_pending() {
                    tokio::task::yield_now().await;
                }
            };
            tokio::select! {
                biased;
                _ = &mut run => panic!("batch finished before navigation settled"),
                result = tokio::time::timeout(std::time::Duration::from_secs(2), pending) => {
                    result.expect("click requested a main frame navigation");
                }
            }
            if commit {
                mock.document.fetch_add(1, Ordering::SeqCst);
                runner
                    .cdp
                    .handle_event("Page.frameNavigated", json!({"frame":{"id":"f1"}}));
            } else {
                runner
                    .cdp
                    .handle_event("Page.frameStoppedLoading", json!({"frameId":"f1"}));
            }
            let report = run.await;
            let interrupted = stop && commit;
            assert_eq!(
                report.stopped_reason,
                interrupted.then_some(BrowserStopReason::Navigation)
            );
            assert_eq!(report.completed, !interrupted);
            assert_eq!(
                report.steps.last().unwrap().snapshot.is_some(),
                !interrupted
            );
        }
    }

    #[tokio::test]
    async fn fails_before_input_on_occlusion_navigation_or_replaced_snapshot() {
        let (runner, transport) = fixture_runner();
        let click = |reference| {
            fixture_batch(vec![BrowserAction::Click {
                pointer: Default::default(),
                ref_id: Some(reference),
                coordinate: None,
            }])
        };
        let first = fixture_ref(&runner).await;
        transport.obscured.store(true, Ordering::SeqCst);
        let blocked = runner.run_batch(click(first.clone())).await;
        assert!(!blocked.completed);
        assert!(blocked.steps[0].summary.contains("被其他元素遮挡"));
        assert_eq!(transport.clicks.load(Ordering::SeqCst), 0);
        transport.obscured.store(false, Ordering::SeqCst);

        // The page was reloaded outside the runner. The URL itself did not change.
        transport.document.fetch_add(1, Ordering::SeqCst);
        let stale = runner.run_batch(click(first)).await;
        assert!(!stale.completed);
        assert!(stale.steps[0].summary.contains("已过期"));

        let old_snapshot = fixture_ref(&runner).await;
        let current = fixture_ref(&runner).await;
        assert_ne!(old_snapshot, current);
        assert!(!runner.run_batch(click(old_snapshot)).await.completed);
        assert_eq!(transport.clicks.load(Ordering::SeqCst), 0);

        assert!(runner.run_batch(click(current)).await.completed);
        assert_eq!(transport.clicks.load(Ordering::SeqCst), 1);
    }
}
