//! `builtin:browser-use` multi-step batch runner (`browser_run`) over zero-port [`CdpSession`].
//!
//! Automatically attaches per-step Console/Network diagnostic deltas to every action result,
//! enforces [`SitePolicy`] + [`BrowserApprovalGate`], and supports `request_human` handoff.

use std::collections::{BTreeMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use base64::Engine as _;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use url::{Origin, Url};

use crate::ax_prune::{
    BrowserNodeSource, DEFAULT_MAX_AX_BYTES, PrunedAxNode, PrunedAxSnapshot, SnapshotFilterOpts,
    SubFrameAxTree, prune_with_subframes,
};
use crate::cdp::{
    CdpSession, ConsoleDiagnostic, DiagnosticsDelta, DownloadEntry, NetworkRequestEntry,
};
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

/// Page load readiness target for `BrowserAction::Wait`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum LoadState {
    #[serde(alias = "domcontentloaded")]
    DomContentLoaded,
    Load,
}

/// Element lifecycle state predicate for `BrowserAction::Wait` with a CSS selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SelectorState {
    Attached,
    Detached,
    Visible,
    Hidden,
}

/// Safe read-only semantic element query (runs in an isolated execution world on both CEF and local Chrome).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct BrowserElementQuery {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub test_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_selector: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribute: Option<String>,
    #[serde(default = "default_query_limit")]
    pub limit: usize,
}

const fn default_query_limit() -> usize {
    20
}

/// High-level semantic & visual browser actions exposed by `builtin:browser-use`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum BrowserAction {
    Navigate {
        url: String,
    },
    Snapshot {
        #[serde(default = "default_ax_budget", alias = "maxBytes")]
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
        #[serde(default, alias = "fullPage")]
        full_page: bool,
        /// Optional viewport crop `[x, y, width, height]` in CSS pixels.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        clip: Option<[f64; 4]>,
        /// Optional snapshot element ref to crop the screenshot around.
        #[serde(
            default,
            alias = "refId",
            alias = "ref",
            skip_serializing_if = "Option::is_none"
        )]
        ref_id: Option<String>,
    },
    Click {
        /// Opaque ARIA reference from the latest `Snapshot`.
        #[serde(
            default,
            alias = "refId",
            alias = "ref",
            skip_serializing_if = "Option::is_none"
        )]
        ref_id: Option<String>,
        /// Fallback viewport coordinates for Canvas/WebGL controls without ARIA nodes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        #[serde(default)]
        force: bool,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "dblclick")]
    DoubleClick {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        #[serde(default)]
        force: bool,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "tripleclick")]
    TripleClick {
        #[serde(
            default,
            alias = "refId",
            alias = "ref",
            skip_serializing_if = "Option::is_none"
        )]
        ref_id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
        #[serde(default)]
        force: bool,
        #[serde(flatten)]
        pointer: BrowserClickOptions,
    },
    #[serde(alias = "left_click_drag")]
    Drag {
        start: [f64; 2],
        end: [f64; 2],
    },
    Hover {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        #[serde(default)]
        force: bool,
    },
    Select {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        #[serde(alias = "text", alias = "label", alias = "option")]
        value: String,
    },
    Fill {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        #[serde(alias = "value")]
        text: String,
    },
    Wait {
        #[serde(default, alias = "waitForText")]
        text: Option<String>,
        #[serde(default, alias = "waitForSelector")]
        selector: Option<String>,
        #[serde(
            default,
            alias = "selectorState",
            skip_serializing_if = "Option::is_none"
        )]
        selector_state: Option<SelectorState>,
        #[serde(default, alias = "urlPattern", skip_serializing_if = "Option::is_none")]
        url_pattern: Option<String>,
        #[serde(default, alias = "loadState", skip_serializing_if = "Option::is_none")]
        load_state: Option<LoadState>,
        #[serde(default, alias = "ms", alias = "durationMs")]
        duration_ms: Option<u64>,
        #[serde(default = "default_wait_timeout", alias = "timeoutMs")]
        timeout_ms: u64,
    },
    /// Waits for a main-frame navigation (or matching URL pattern) after an action.
    ExpectNavigation {
        #[serde(default, alias = "urlPattern", skip_serializing_if = "Option::is_none")]
        url_pattern: Option<String>,
        #[serde(default = "default_wait_timeout", alias = "timeoutMs")]
        timeout_ms: u64,
    },
    /// Waits for a browser download to finish and optionally copies it into the Host-bound workspace path.
    WaitForDownload {
        #[serde(default = "default_wait_timeout", alias = "timeoutMs")]
        timeout_ms: u64,
        #[serde(default, alias = "saveTo", skip_serializing_if = "Option::is_none")]
        save_to: Option<String>,
    },
    Dialog {
        accept: bool,
        #[serde(default, alias = "promptText")]
        prompt_text: Option<String>,
    },
    Type {
        #[serde(
            default,
            alias = "refId",
            alias = "ref",
            skip_serializing_if = "Option::is_none"
        )]
        ref_id: Option<String>,
        #[serde(alias = "value")]
        text: String,
        #[serde(default, alias = "pressEnter")]
        press_enter: bool,
    },
    #[serde(alias = "key")]
    PressKey {
        #[serde(alias = "press", alias = "combo")]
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
        /// Ergonomic alternative to `delta_x`/`delta_y`: `"up" | "down" | "left" | "right"`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        direction: Option<String>,
        /// Optional scroll step multiplier when using `direction` (default `3`, ~120px/step).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        amount: Option<f64>,
    },
    ScrollTo {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
    },
    UploadFile {
        #[serde(alias = "refId", alias = "ref")]
        ref_id: String,
        paths: Vec<String>,
    },
    Eval {
        #[serde(alias = "code", alias = "script")]
        expression: String,
    },
    /// Safe read-only page text extraction inside `browser_run` (matches standalone `browser_get_text`).
    #[serde(alias = "get_page_text")]
    GetText {
        #[serde(default = "default_page_text_chars", alias = "maxChars")]
        max_chars: usize,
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

const fn default_page_text_chars() -> usize {
    16_000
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
            Self::ExpectNavigation { .. } => "browser_expect_navigation",
            Self::WaitForDownload { .. } => "browser_wait_for_download",
            Self::Dialog { .. } => "browser_dialog",
            Self::Type { .. } => "browser_type",
            Self::PressKey { .. } => "browser_press_key",
            Self::Scroll { .. } => "browser_scroll",
            Self::ScrollTo { .. } => "browser_scroll_to",
            Self::UploadFile { .. } => "browser_upload_file",
            Self::Eval { .. } => "browser_eval",
            Self::GetText { .. } => "browser_get_text",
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
    /// Normalized page or target origin (`https://host[:port]`) used to scope session grants.
    pub origin: Option<String>,
    /// Whether the Host may offer/persist a per-session grant for this specific prompt.
    pub can_persist: bool,
    /// Explicit high-risk flag that bypasses `FullAccess` auto-approval and session grants.
    pub hard_high_risk: bool,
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
    /// Authoritative thread workspace root injected by Host (never deserialized from LLM JSON).
    #[serde(skip)]
    pub workspace_root: Option<PathBuf>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub screenshot_mime_type: Option<String>,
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
    frame_id: Option<String>,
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

pub type KillSwitchCheck = Arc<dyn Fn() -> bool + Send + Sync>;

/// Drives one tab through [`CdpSession`] with ref resolution and policy enforcement.
pub struct BrowserRunner {
    cdp: Arc<CdpSession>,
    policy: Arc<RwLock<SitePolicy>>,
    approval_gate: Arc<dyn BrowserApprovalGate>,
    highlight_sink: Option<TargetHighlightSink>,
    kill_switch_check: Option<KillSwitchCheck>,
    last_snapshot: Mutex<Option<ObservedPage>>,
    approved_confirmation_origins: Mutex<HashSet<String>>,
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
        Self::new_with_shared_policy(cdp, Arc::new(RwLock::new(policy)), approval_gate)
    }

    /// Creates a runner backed by a live shared `SitePolicy` handle so settings reloads apply
    /// immediately to already-open tabs.
    #[must_use]
    pub fn new_with_shared_policy(
        cdp: Arc<CdpSession>,
        policy: Arc<RwLock<SitePolicy>>,
        approval_gate: Arc<dyn BrowserApprovalGate>,
    ) -> Self {
        Self {
            cdp,
            policy,
            approval_gate,
            highlight_sink: None,
            kill_switch_check: None,
            last_snapshot: Mutex::new(None),
            approved_confirmation_origins: Mutex::new(HashSet::new()),
            batch: Mutex::new(()),
            current_url: Arc::new(Mutex::new("about:blank".to_owned())),
            current_title: Arc::new(Mutex::new(String::new())),
            local_chrome_origin: None,
        }
    }

    /// Attaches a kill-switch probe checked before every action in `run_batch_with_approval`.
    #[must_use]
    pub fn with_kill_switch_check(mut self, check: KillSwitchCheck) -> Self {
        self.kill_switch_check = Some(check);
        self
    }

    #[must_use]
    pub fn is_kill_switch_tripped(&self) -> bool {
        self.kill_switch_check.as_ref().is_some_and(|cb| cb())
    }

    /// Enforces `SitePolicy` (including `RequireConfirmation` approval) against the currently
    /// loaded document before running standalone observation or mutation helpers.
    pub async fn enforce_live_document_policy(
        &self,
        thread_id: &str,
        run_id: &str,
        tab_id: &str,
        action_kind: &str,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<(), String> {
        let doc = self.document().await?;
        let req = BrowserBatchRequest {
            tab_id: tab_id.to_owned(),
            thread_id: thread_id.to_owned(),
            run_id: run_id.to_owned(),
            actions: Vec::new(),
            stop_on_navigation: false,
            workspace_root: None,
        };
        self.enforce_document_site_policy_with_approval(&doc.url, &req, approval, action_kind)
            .await
    }

    /// Enforces hard `SitePolicy::Deny` on the currently loaded document (for read-only diagnostics).
    pub async fn enforce_live_document_not_denied(&self) -> Result<(), String> {
        let doc = self.document().await?;
        self.enforce_document_site_policy(&doc.url)
    }

    /// Returns `Ok(())` only if the currently loaded document is permitted without prompting
    /// (`Allow`, or `RequireConfirmation` whose origin was already approved in this session).
    pub async fn enforce_live_document_permitted_without_prompt(&self) -> Result<(), String> {
        let doc = self.document().await?;
        if doc.url.is_empty() || doc.url.eq_ignore_ascii_case("about:blank") {
            return Ok(());
        }
        match self
            .policy_snapshot()
            .evaluate_url(&doc.url)
            .map_err(|e| e.to_string())?
        {
            SiteAccessDecision::Deny { reason } => Err(reason),
            SiteAccessDecision::Allow => Ok(()),
            SiteAccessDecision::RequireConfirmation { reason } => {
                if let Some(orig) = origin_label(&doc.url)
                    && self
                        .approved_confirmation_origins
                        .lock()
                        .await
                        .contains(&orig)
                {
                    Ok(())
                } else {
                    Err(reason)
                }
            }
        }
    }

    pub(super) async fn frame_url_by_id(&self, frame_id: &str) -> Option<String> {
        fn find_url(node: &Value, target: &str) -> Option<String> {
            if node["frame"]["id"].as_str() == Some(target) {
                return node["frame"]["url"].as_str().map(ToOwned::to_owned);
            }
            for child in node["childFrames"].as_array().into_iter().flatten() {
                if let Some(found) = find_url(child, target) {
                    return Some(found);
                }
            }
            None
        }
        let tree = self.cdp.call("Page.getFrameTree", json!({})).await.ok()?;
        find_url(&tree["frameTree"], frame_id)
    }

    #[must_use]
    pub fn policy_snapshot(&self) -> SitePolicy {
        self.policy
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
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

    /// Lists downloads tracked on this tab.
    #[must_use]
    pub fn list_downloads(&self) -> Vec<DownloadEntry> {
        self.cdp.list_downloads()
    }

    /// Captures a single PNG screenshot as raw bytes (used by GIF/WebM recording).
    pub async fn capture_png_bytes(&self) -> Result<Vec<u8>, String> {
        let doc = self.document().await?;
        self.enforce_document_site_policy(&doc.url)?;
        let res = self
            .cdp
            .call(
                "Page.captureScreenshot",
                json!({ "format": "png", "captureBeyondViewport": false }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let b64 = res
            .get("data")
            .and_then(Value::as_str)
            .ok_or_else(|| "Page.captureScreenshot missing `data`".to_owned())?;
        base64::engine::general_purpose::STANDARD
            .decode(b64.as_bytes())
            .map_err(|e| format!("PNG base64 解码失败：{e}"))
    }

    /// Evaluates a fixed internal script inside a dedicated isolated world (zero page global pollution).
    pub async fn eval_in_isolated_world(
        &self,
        world_name: &str,
        expression: &str,
        await_promise: bool,
    ) -> Result<Value, String> {
        self.eval_in_isolated_world_with_timeout(
            world_name,
            expression,
            await_promise,
            std::time::Duration::from_secs(30),
        )
        .await
    }

    /// Evaluates a fixed internal script inside a dedicated isolated world with an explicit CDP timeout.
    pub async fn eval_in_isolated_world_with_timeout(
        &self,
        world_name: &str,
        expression: &str,
        await_promise: bool,
        timeout: std::time::Duration,
    ) -> Result<Value, String> {
        self.cdp
            .call("Page.enable", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let doc = self.document().await?;
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": doc.frame_id, "worldName": world_name }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let ctx_id = world["executionContextId"]
            .as_i64()
            .ok_or("缺少隔离执行上下文")?;
        let res = self
            .cdp
            .call_with_timeout(
                "Runtime.evaluate",
                json!({
                    "expression": expression,
                    "contextId": ctx_id,
                    "awaitPromise": await_promise,
                    "returnByValue": true,
                }),
                timeout,
            )
            .await
            .map_err(|e| e.to_string())?;
        if res.get("exceptionDetails").is_some() {
            return Err("隔离脚本执行异常".to_owned());
        }
        Ok(res["result"]["value"].clone())
    }

    /// Inserts UTF-8 text into the currently focused browser input via CDP without touching the OS clipboard.
    pub async fn insert_text_isolated(&self, text: &str) -> Result<(), String> {
        let _guard = self.batch.lock().await;
        if self.cdp.dialog_open() {
            return Err("JavaScript 对话框正在等待回应，请先处理对话框".into());
        }
        let doc = self.document().await?;
        self.enforce_document_site_policy(&doc.url)?;
        let req = BrowserBatchRequest {
            thread_id: String::new(),
            run_id: String::new(),
            tab_id: String::new(),
            actions: Vec::new(),
            stop_on_navigation: true,
            workspace_root: None,
        };
        if let Some(reason) = self
            .sensitive_action(
                &BrowserAction::Type {
                    ref_id: None,
                    text: String::new(),
                    press_enter: false,
                },
                &req,
            )
            .await?
        {
            return Err(format!(
                "{reason}，请改用 browser_request_human 交由人工输入"
            ));
        }
        self.cdp
            .input("Input.insertText", json!({ "text": text }))
            .await?;
        Ok(())
    }

    /// Stages PNG/image bytes into a private `0o700`/`0o600` temp file and injects them into an
    /// `<input type="file">` matched by `ref_id` after explicit approval through `approval`.
    #[allow(clippy::too_many_arguments)]
    pub async fn upload_image_bytes(
        &self,
        ref_id: &str,
        image_bytes: &[u8],
        filename: &str,
        thread_id: &str,
        run_id: &str,
        tab_id: &str,
        approval: &dyn BrowserApprovalGate,
    ) -> Result<String, String> {
        let _guard = self.batch.lock().await;
        if image_bytes.is_empty() {
            return Err("待上传的图片内容为空".into());
        }
        if image_bytes.len() > 20 * 1024 * 1024 {
            return Err("上传图片超过 20 MiB 上限".into());
        }
        let doc = self.document().await?;
        self.enforce_document_site_policy(&doc.url)?;
        let page_origin = origin_label(&doc.url);
        let clean_name: String = Path::new(filename)
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "screenshot.png".to_owned())
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        let decision = approval
            .request_approval(BrowserApprovalPrompt {
                thread_id: thread_id.to_owned(),
                run_id: run_id.to_owned(),
                tab_id: tab_id.to_owned(),
                action_kind: "browser_upload_image".to_owned(),
                reason: format!(
                    "向站点 {} 的网页控件上传图片 `{clean_name}`（{} 字节）需要确认",
                    page_origin.as_deref().unwrap_or(&doc.url),
                    image_bytes.len()
                ),
                origin: page_origin,
                can_persist: false,
                hard_high_risk: true,
            })
            .await?;
        if decision == BrowserApprovalOutcome::Deny {
            return Err("用户拒绝了网页图片上传".into());
        }
        let req = BrowserBatchRequest {
            thread_id: thread_id.to_owned(),
            run_id: run_id.to_owned(),
            tab_id: tab_id.to_owned(),
            actions: Vec::new(),
            stop_on_navigation: true,
            workspace_root: None,
        };
        let target = self.resolve_ref(ref_id, &req).await?;
        let stage_dir = private_upload_stage_dir()?;
        let staged = stage_dir.join(format!("{}-{clean_name}", uuid::Uuid::new_v4().simple()));
        write_private_file(&staged, image_bytes)?;
        let staged_str = staged.to_string_lossy().into_owned();
        let res = self
            .cdp
            .call(
                "DOM.setFileInputFiles",
                json!({
                    "backendNodeId": target.id,
                    "files": [staged_str],
                }),
            )
            .await
            .map_err(|e| e.to_string());
        if res.is_err() {
            drop(std::fs::remove_file(&staged));
        }
        res?;
        Ok(format!(
            "已向 {ref_id} 注入图片 `{clean_name}`（{} 字节）",
            image_bytes.len()
        ))
    }

    /// Runs a safe read-only semantic element query inside an isolated execution world (works on
    /// both built-in CEF and `local_chrome` without arbitrary `browser_eval` confirmation friction).
    pub async fn query_elements(&self, query: BrowserElementQuery) -> Result<Value, String> {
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
                json!({ "frameId": doc.frame_id, "worldName": "pigcode-query" }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let ctx_id = world["executionContextId"]
            .as_i64()
            .ok_or("缺少元素查询隔离上下文")?;
        let q_json = serde_json::to_string(&query).map_err(|e| e.to_string())?;
        let expr = format!(
            r#"((q) => {{
                let rootDoc = document;
                let frameOffX = 0, frameOffY = 0;
                if (q.frameSelector) {{
                    const ifr = document.querySelector(q.frameSelector);
                    if (!ifr || !ifr.contentDocument) {{
                        return {{ error: '找不到匹配或同源可读的 iframe: ' + q.frameSelector }};
                    }}
                    const ir = ifr.getBoundingClientRect();
                    frameOffX = ir.left + ifr.clientLeft;
                    frameOffY = ir.top + ifr.clientTop;
                    rootDoc = ifr.contentDocument;
                }}
                const isVisible = (el) => {{
                    if (!el || !el.isConnected) return false;
                    const st = (el.ownerDocument.defaultView || window).getComputedStyle(el);
                    if (!st || st.visibility === 'hidden' || st.display === 'none' || parseFloat(st.opacity) === 0) return false;
                    const r = el.getBoundingClientRect();
                    return r.width > 0 && r.height > 0;
                }};
                const implicitRole = (el) => {{
                    const explicit = el.getAttribute('role');
                    if (explicit) return explicit.toLowerCase();
                    const tag = el.tagName.toLowerCase();
                    if (tag === 'button') return 'button';
                    if (tag === 'a' && el.hasAttribute('href')) return 'link';
                    if (tag === 'textarea') return 'textbox';
                    if (tag === 'select') return 'combobox';
                    if (tag === 'input') {{
                        const t = (el.type || 'text').toLowerCase();
                        if (t === 'checkbox') return 'checkbox';
                        if (t === 'radio') return 'radio';
                        if (['button','submit','reset'].includes(t)) return 'button';
                        return 'textbox';
                    }}
                    if (/^h[1-6]$/.test(tag)) return 'heading';
                    return tag;
                }};
                const labelText = (el) => {{
                    const parts = [
                        el.getAttribute('aria-label'),
                        el.getAttribute('placeholder'),
                        el.getAttribute('title'),
                        Array.from(el.labels || []).map(l => (l.innerText || '').trim()).join(' '),
                    ];
                    return parts.filter(Boolean).join(' ').trim();
                }};
                let pool;
                try {{
                    pool = q.selector
                        ? Array.from(rootDoc.querySelectorAll(q.selector))
                        : Array.from(rootDoc.querySelectorAll('a,button,input,textarea,select,[role],[data-testid],h1,h2,h3,h4,h5,h6,label,p,span,div,li,td,th,img,video,audio,canvas'));
                }} catch (err) {{
                    return {{ error: '无效的 CSS 选择器: ' + String(err) }};
                }}
                const wantRole = q.role ? q.role.trim().toLowerCase() : null;
                const wantText = q.text ? q.text.trim().toLowerCase() : null;
                const wantLabel = q.label ? q.label.trim().toLowerCase() : null;
                const wantPlaceholder = q.placeholder ? q.placeholder.trim().toLowerCase() : null;
                const wantTestId = q.testId ? q.testId.trim() : null;
                const matches = [];
                for (const el of pool) {{
                    if (wantTestId && el.getAttribute('data-testid') !== wantTestId) continue;
                    const role = implicitRole(el);
                    if (wantRole && role !== wantRole) continue;
                    const lbl = labelText(el);
                    if (wantLabel && !lbl.toLowerCase().includes(wantLabel)) continue;
                    const ph = el.getAttribute('placeholder') || '';
                    if (wantPlaceholder && !ph.toLowerCase().includes(wantPlaceholder)) continue;
                    const txt = (el.innerText || el.textContent || '').trim();
                    if (wantText && !txt.toLowerCase().includes(wantText) && !lbl.toLowerCase().includes(wantText)) continue;
                    const isPw = el.tagName === 'INPUT' && (el.type || '').toLowerCase() === 'password';
                    const r = el.getBoundingClientRect();
                    matches.push({{
                        tag: el.tagName.toLowerCase(),
                        id: el.id || null,
                        role,
                        name: (lbl || txt).slice(0, 160) || null,
                        text: txt.slice(0, 200),
                        value: isPw ? '[REDACTED]' : (typeof el.value === 'string' ? el.value.slice(0, 200) : null),
                        visible: isVisible(el),
                        enabled: !el.matches(':disabled') && el.getAttribute('aria-disabled') !== 'true',
                        checked: typeof el.checked === 'boolean' ? el.checked : null,
                        attributeValue: q.attribute ? el.getAttribute(q.attribute) : null,
                        boundingBox: [Math.round(r.x + frameOffX), Math.round(r.y + frameOffY), Math.round(r.width), Math.round(r.height)],
                    }});
                }}
                const limit = Math.max(1, Math.min(100, q.limit || 20));
                return {{
                    url: location.href,
                    count: matches.length,
                    matches: matches.slice(0, limit),
                    untrustedWebContent: true,
                }};
            }})({q_json})"#
        );
        let eval = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "contextId": ctx_id,
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.require_document(&doc).await?;
        let val = eval["result"]["value"].clone();
        if let Some(err) = val.get("error").and_then(Value::as_str) {
            return Err(err.to_owned());
        }
        Ok(val)
    }

    /// Inspects the deepest DOM element at viewport `(x, y)` (penetrating `shadowRoot` and same-origin
    /// `iframe`s) inside an isolated execution world.
    pub async fn element_info_at(&self, x: f64, y: f64) -> Result<Value, String> {
        if !x.is_finite() || !y.is_finite() {
            return Err("查询坐标必须为有限数值".into());
        }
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
                json!({ "frameId": doc.frame_id, "worldName": "pigcode-element-info" }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let ctx_id = world["executionContextId"]
            .as_i64()
            .ok_or("缺少元素命中检测隔离上下文")?;
        let expr = format!(
            r#"((px, py) => {{
                let root = document, cx = px, cy = py, offX = 0, offY = 0, prev = null, frameUrl = location.href;
                for (let d = 0; d < 16; d++) {{
                    const el = root.elementFromPoint(cx, cy);
                    if (!el || el === prev) break;
                    prev = el;
                    if (el.localName === 'iframe' || el.localName === 'frame') {{
                        if (!el.contentDocument) break;
                        const box = el.getBoundingClientRect();
                        const dx = box.left + el.clientLeft;
                        const dy = box.top + el.clientTop;
                        cx -= dx;
                        cy -= dy;
                        offX += dx;
                        offY += dy;
                        frameUrl = el.src || frameUrl;
                        root = el.contentDocument;
                    }} else if (el.shadowRoot) {{
                        root = el.shadowRoot;
                    }} else {{
                        break;
                    }}
                }}
                if (!prev) return {{ found: false, x: px, y: py }};
                const isPw = prev.tagName === 'INPUT' && (prev.type || '').toLowerCase() === 'password';
                const r = prev.getBoundingClientRect();
                const st = (prev.ownerDocument.defaultView || window).getComputedStyle(prev);
                return {{
                    found: true,
                    frameUrl,
                    tag: prev.tagName.toLowerCase(),
                    id: prev.id || null,
                    classes: typeof prev.className === 'string' ? prev.className.split(/\s+/).filter(Boolean).slice(0, 12) : [],
                    role: prev.getAttribute('role') || prev.tagName.toLowerCase(),
                    name: (prev.getAttribute('aria-label') || prev.getAttribute('title') || prev.innerText || '').trim().slice(0, 160) || null,
                    href: prev.href || prev.closest?.('a')?.href || null,
                    src: prev.currentSrc || prev.src || null,
                    text: (prev.innerText || prev.textContent || '').trim().slice(0, 240),
                    value: isPw ? '[REDACTED]' : (typeof prev.value === 'string' ? prev.value.slice(0, 200) : null),
                    isPassword: isPw,
                    visible: !!st && st.display !== 'none' && st.visibility !== 'hidden' && r.width > 0 && r.height > 0,
                    enabled: !prev.matches(':disabled'),
                    checked: typeof prev.checked === 'boolean' ? prev.checked : null,
                    boundingBox: [Math.round(r.x + offX), Math.round(r.y + offY), Math.round(r.width), Math.round(r.height)],
                    untrustedWebContent: true,
                }};
            }})({x}, {y})"#
        );
        let eval = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "contextId": ctx_id,
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        self.require_document(&doc).await?;
        Ok(eval["result"]["value"].clone())
    }

    /// Downloads media (`<img>`, `<canvas>`, `<video>`, `<audio>`, or authenticated page-origin URL)
    /// inside the tab's isolated world and writes it into a validated workspace path.
    pub async fn download_media(
        &self,
        ref_id: Option<&str>,
        url: Option<&str>,
        save_to: &str,
        workspace_root: &Path,
        thread_id: &str,
        run_id: &str,
    ) -> Result<Value, String> {
        let _guard = self.batch.lock().await;
        let dest = validate_workspace_write_path(Path::new(save_to), workspace_root)?;
        self.cdp
            .call("Page.enable", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        let doc = self.document().await?;
        self.enforce_document_site_policy(&doc.url)?;

        let (b64_data, mime) = if let Some(reference) = ref_id.filter(|s| !s.trim().is_empty()) {
            let req = BrowserBatchRequest {
                thread_id: thread_id.to_owned(),
                run_id: run_id.to_owned(),
                tab_id: String::new(),
                actions: Vec::new(),
                stop_on_navigation: true,
                workspace_root: Some(workspace_root.to_path_buf()),
            };
            let target = self.resolve_ref(reference, &req).await?;
            let frame_for_world = target.frame_id.as_deref().unwrap_or(doc.frame_id.as_str());
            let world = self
                .cdp
                .call(
                    "Page.createIsolatedWorld",
                    json!({ "frameId": frame_for_world, "worldName": "pigcode-media" }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let ctx_id = world["executionContextId"]
                .as_i64()
                .ok_or("缺少媒体下载隔离上下文")?;
            let resolved = self
                .cdp
                .call(
                    "DOM.resolveNode",
                    json!({
                        "backendNodeId": target.id,
                        "executionContextId": ctx_id,
                        "objectGroup": "pigcode-media",
                    }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let obj_id = resolved["object"]["objectId"]
                .as_str()
                .ok_or("找不到目标媒体元素，请重新获取快照")?;
            const INSPECT_MEDIA_FN: &str = r#"function() {
                const el = this;
                if (el instanceof HTMLCanvasElement) {
                    const dataUrl = el.toDataURL('image/png');
                    const idx = dataUrl.indexOf(',');
                    const base64 = idx >= 0 ? dataUrl.slice(idx + 1) : '';
                    if (base64.length > 14 * 1024 * 1024) {
                        return { error: 'Canvas 导出超过 10 MiB 传输上限' };
                    }
                    return { kind: 'canvas', mime: 'image/png', base64 };
                }
                const mediaEl = el.matches('img,video,audio,source,a') ? el : el.querySelector('img,video,audio,source,a');
                const src = mediaEl ? (mediaEl.currentSrc || mediaEl.src || mediaEl.href) : null;
                if (!src) return { error: '目标元素没有可下载的媒体 src/href 或 canvas 数据' };
                return { kind: 'url', src: String(src) };
            }"#;
            let res = self
                .cdp
                .call(
                    "Runtime.callFunctionOn",
                    json!({
                        "objectId": obj_id,
                        "functionDeclaration": INSPECT_MEDIA_FN,
                        "returnByValue": true,
                    }),
                )
                .await
                .map_err(|e| e.to_string())?;
            drop(
                self.cdp
                    .call("Runtime.releaseObject", json!({ "objectId": obj_id }))
                    .await,
            );
            let val = &res["result"]["value"];
            if let Some(err) = val.get("error").and_then(Value::as_str) {
                return Err(err.to_owned());
            }
            match val.get("kind").and_then(Value::as_str) {
                Some("canvas") => (
                    val["base64"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .ok_or("未能读取 Canvas 图像数据")?
                        .to_owned(),
                    val["mime"].as_str().unwrap_or("image/png").to_owned(),
                ),
                Some("url") => {
                    let src = val["src"]
                        .as_str()
                        .filter(|s| !s.trim().is_empty())
                        .ok_or("媒体元素缺少有效 URL")?;
                    self.fetch_validated_media_url(src, &doc, ctx_id).await?
                }
                _ => return Err("未能解析目标媒体元素".into()),
            }
        } else if let Some(media_url) = url.filter(|s| !s.trim().is_empty()) {
            let world = self
                .cdp
                .call(
                    "Page.createIsolatedWorld",
                    json!({ "frameId": doc.frame_id, "worldName": "pigcode-media" }),
                )
                .await
                .map_err(|e| e.to_string())?;
            let ctx_id = world["executionContextId"]
                .as_i64()
                .ok_or("缺少媒体下载隔离上下文")?;
            self.fetch_validated_media_url(media_url, &doc, ctx_id)
                .await?
        } else {
            return Err("browser_download_media 需要提供 refId 或 url".into());
        };

        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64_data.as_bytes())
            .map_err(|e| format!("媒体数据 Base64 解码失败：{e}"))?;
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("无法创建目标目录：{e}"))?;
        }
        std::fs::write(&dest, &bytes).map_err(|e| format!("写入下载媒体失败：{e}"))?;
        Ok(json!({
            "savedPath": dest.to_string_lossy(),
            "bytes": bytes.len(),
            "mimeType": mime,
        }))
    }

    async fn fetch_validated_media_url(
        &self,
        raw_url: &str,
        doc: &DocumentVersion,
        ctx_id: i64,
    ) -> Result<(String, String), String> {
        let resolved_url = Url::parse(raw_url)
            .or_else(|_| Url::parse(&doc.url).and_then(|base| base.join(raw_url)))
            .map_err(|e| format!("无效的媒体下载 URL：{e}"))?;
        if resolved_url.scheme() == "data" {
            let rest = resolved_url.path();
            if let Some((meta, data)) = rest.split_once(',') {
                let mime = meta
                    .split(';')
                    .next()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("application/octet-stream")
                    .to_owned();
                if meta.ends_with(";base64") {
                    if data.len() > 14 * 1024 * 1024 {
                        return Err("媒体 data URL 超过 10 MiB 安全上限".into());
                    }
                    return Ok((data.to_owned(), mime));
                }
            }
            return Err("不支持非 Base64 编码的 data: 媒体 URL".into());
        }
        let resolved_str = resolved_url.as_str();
        if let Some(origin) = &self.local_chrome_origin {
            Self::require_chrome_origin(origin, resolved_str)?;
        }
        match self
            .policy_snapshot()
            .evaluate_url(resolved_str)
            .map_err(|e| e.to_string())?
        {
            SiteAccessDecision::Allow => {}
            SiteAccessDecision::Deny { reason }
            | SiteAccessDecision::RequireConfirmation { reason } => return Err(reason),
        }
        let expr = format!(
            r#"(async (u) => {{
                const resp = await fetch(u, {{ credentials: 'include', redirect: 'error' }});
                if (!resp.ok) return {{ error: '下载失败: HTTP ' + resp.status }};
                const buf = new Uint8Array(await resp.arrayBuffer());
                if (buf.byteLength > 10 * 1024 * 1024) return {{ error: '媒体文件超过 10 MiB 安全上限' }};
                let bin = '';
                for (let i = 0; i < buf.length; i += 0x8000) {{
                    bin += String.fromCharCode.apply(null, buf.subarray(i, i + 0x8000));
                }}
                return {{ mime: resp.headers.get('content-type') || 'application/octet-stream', base64: btoa(bin) }};
            }})({})"#,
            json!(resolved_str)
        );
        let res = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": expr,
                    "contextId": ctx_id,
                    "awaitPromise": true,
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let val = &res["result"]["value"];
        if let Some(err) = val.get("error").and_then(Value::as_str) {
            return Err(err.to_owned());
        }
        Ok((
            val["base64"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or("未能读取媒体二进制数据")?
                .to_owned(),
            val["mime"]
                .as_str()
                .unwrap_or("application/octet-stream")
                .to_owned(),
        ))
    }

    async fn collect_subframe_ax_trees(&self) -> Vec<SubFrameAxTree> {
        let Ok(tree) = self.cdp.call("Page.getFrameTree", json!({})).await else {
            return Vec::new();
        };
        let mut child_frames: Vec<(String, String)> = Vec::new();
        fn walk_children(node: &Value, out: &mut Vec<(String, String)>) {
            if let Some(children) = node.get("childFrames").and_then(Value::as_array) {
                for child in children {
                    if out.len() >= 12 {
                        break;
                    }
                    let frame = &child["frame"];
                    if let Some(id) = frame.get("id").and_then(Value::as_str)
                        && !id.is_empty()
                    {
                        let url = frame
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or("about:blank")
                            .to_owned();
                        out.push((id.to_owned(), url));
                    }
                    walk_children(child, out);
                }
            }
        }
        walk_children(&tree["frameTree"], &mut child_frames);

        let main_url = tree["frameTree"]["frame"]
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let main_origin = origin_label(main_url);
        let policy = self.policy_snapshot();
        let approved = self.approved_confirmation_origins.lock().await.clone();

        let mut out = Vec::with_capacity(child_frames.len());
        for (frame_id, frame_url) in child_frames {
            if !frame_url.is_empty()
                && !frame_url.eq_ignore_ascii_case("about:blank")
                && !frame_url.eq_ignore_ascii_case("about:srcdoc")
            {
                if let Some(ref origin) = self.local_chrome_origin
                    && Self::require_chrome_origin(origin, &frame_url).is_err()
                {
                    continue;
                }
                match policy.evaluate_url(&frame_url) {
                    Ok(SiteAccessDecision::Allow) => {}
                    Ok(SiteAccessDecision::RequireConfirmation { .. }) => {
                        let frame_orig = origin_label(&frame_url);
                        let permitted = frame_orig.as_ref().is_some_and(|orig| {
                            approved.contains(orig) || main_origin.as_ref() == Some(orig)
                        });
                        if !permitted {
                            continue;
                        }
                    }
                    Ok(SiteAccessDecision::Deny { .. }) | Err(_) => continue,
                }
            }
            if let Ok(raw_ax_tree) = self
                .cdp
                .call(
                    "Accessibility.getFullAXTree",
                    json!({ "frameId": frame_id }),
                )
                .await
            {
                out.push(SubFrameAxTree {
                    frame_id,
                    frame_url,
                    raw_ax_tree,
                });
            }
        }
        out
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
        let subframes = self.collect_subframe_ax_trees().await;
        let (controls, limited) = self.dom_controls(&document).await;
        self.require_document(&document).await?;
        let title = self.current_title.lock().await.clone();
        // Scan up to 512 KiB so below-the-fold and iframe controls are never missed.
        let full = prune_with_subframes(
            &raw,
            &subframes,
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
        let mut matches: Vec<PrunedAxNode> = full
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
        // Preserve any prior same-document `browser_snapshot` refs instead of wiping them when
        // `browser_find` runs: match by `(backend_dom_node_id, frame_id)` and refresh node
        // metadata (including `is_password` and labels) while preserving existing `ref_id`s.
        const MAX_MERGED_SNAPSHOT_NODES: usize = 2000;
        let mut last = self.last_snapshot.lock().await;
        if let Some(prev) = last.as_mut()
            && prev.thread_id == thread_id
            && prev.document == document
        {
            for (k, v) in label_controls {
                prev.label_controls.insert(k, v);
            }
            let mut indexed_matches = Vec::with_capacity(matches.len());
            for mut node in matches {
                if let Some(dom_id) = node.backend_dom_node_id
                    && let Some(existing) = prev.snapshot.nodes.iter_mut().find(|n| {
                        n.backend_dom_node_id == Some(dom_id)
                            && n.frame_id.as_deref() == node.frame_id.as_deref()
                    })
                {
                    let kept_ref = existing.ref_id.clone();
                    node.ref_id = kept_ref.clone();
                    *existing = node.clone();
                    existing.ref_id = kept_ref;
                    indexed_matches.push(node);
                } else if prev.snapshot.nodes.len() < MAX_MERGED_SNAPSHOT_NODES {
                    let mut candidate = node.ref_id.clone();
                    let mut seq = 1u32;
                    while prev.snapshot.nodes.iter().any(|n| n.ref_id == candidate) {
                        candidate = if seq == 1 {
                            format!("f_{}", node.ref_id)
                        } else {
                            format!("f{seq}_{}", node.ref_id)
                        };
                        seq += 1;
                    }
                    node.ref_id = candidate;
                    if let Some(dom_id) = node.backend_dom_node_id {
                        prev.snapshot
                            .ref_to_dom_node
                            .insert(node.ref_id.clone(), dom_id);
                    }
                    prev.snapshot.nodes.push(node.clone());
                    indexed_matches.push(node);
                }
            }
            matches = indexed_matches;
        } else {
            *last = Some(ObservedPage {
                run_id: run_id.to_owned(),
                thread_id: thread_id.to_owned(),
                document,
                snapshot: full,
                label_controls,
            });
        }
        Ok(matches)
    }

    /// Extracts clean readable text from `<article>` / `<main>` / `document.body` inside an isolated
    /// execution world, truncating inside JS before CDP/IPC transfer so huge pages never blow the
    /// 16 MiB IPC frame limit.
    pub async fn extract_page_text(&self, max_chars: usize) -> Result<Value, String> {
        let _guard = self.batch.lock().await;
        if self.cdp.dialog_open() {
            return Err("JavaScript 对话框正在等待回应，请先处理对话框".into());
        }
        self.cdp
            .call("Page.enable", json!({}))
            .await
            .map_err(|e| e.to_string())?;
        self.extract_page_text_inner(max_chars).await
    }

    async fn extract_page_text_inner(&self, max_chars: usize) -> Result<Value, String> {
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
        let cap = max_chars.clamp(256, 100_000);
        let extract_js = format!(
            r#"(() => {{
                const root = document.querySelector('article, [role="main"], main') || document.body;
                const full = (root ? root.innerText : '') || '';
                const cap = {cap};
                const truncated = full.length > cap;
                const text = truncated ? full.slice(0, cap) : full;
                return {{ title: document.title || '', url: location.href || '', text, truncated }};
            }})()"#
        );
        let eval = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({
                    "expression": extract_js,
                    "contextId": ctx_id,
                    "returnByValue": true,
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        if eval.get("exceptionDetails").is_some() {
            return Err("提取页面文本失败，请重新观察页面".to_owned());
        }
        self.require_document(&doc).await?;
        let val = &eval["result"]["value"];
        let raw_text = val["text"].as_str().unwrap_or("");
        let truncated =
            val["truncated"].as_bool().unwrap_or(false) || raw_text.chars().count() > cap;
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
        const MAX_BATCH_SCREENSHOT_B64_CHARS: usize = 3_400_000;
        let mut cumulative_screenshot_b64: usize = 0;

        for (index, action) in req.actions.iter().enumerate() {
            if self.is_kill_switch_tripped() {
                completed = false;
                steps.push(BrowserStepResult {
                    index,
                    action_kind: action.kind_name().to_owned(),
                    ok: false,
                    summary: "全局急停已激活，已终止后续浏览器操作".to_owned(),
                    snapshot: None,
                    screenshot_base64: None,
                    screenshot_mime_type: None,
                    diagnostics_delta: self.cdp.drain_diagnostics_delta(),
                    awaiting_human: false,
                });
                break;
            }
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
                Ok(Some(mut step)) => {
                    if let Some(b64) = &step.screenshot_base64 {
                        if cumulative_screenshot_b64.saturating_add(b64.len())
                            > MAX_BATCH_SCREENSHOT_B64_CHARS
                            && cumulative_screenshot_b64 > 0
                        {
                            step.screenshot_base64 = None;
                            step.screenshot_mime_type = None;
                            step.summary
                                .push_str("（本批次累计截图已达传输上限，已省略重复图像载荷）");
                        } else {
                            cumulative_screenshot_b64 =
                                cumulative_screenshot_b64.saturating_add(b64.len());
                        }
                    }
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
                        screenshot_mime_type: None,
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
            if let BrowserAction::Navigate { url } = action {
                let normalized = normalize_browser_url(url);
                Self::require_chrome_origin(origin, &normalized)?;
            }
        }
        // Always enforce live SitePolicy (including post-redirect RequireConfirmation/Deny) on
        // the current document before executing any action (except Dialog/RequestHuman/Navigate,
        // where Dialog checks its own origin and Navigate evaluates its target URL explicitly).
        if !matches!(
            action,
            BrowserAction::Dialog { .. }
                | BrowserAction::RequestHuman { .. }
                | BrowserAction::Navigate { .. }
        ) {
            let live_doc = self.document().await?;
            self.enforce_document_site_policy_with_approval(
                &live_doc.url,
                req,
                approval,
                action.kind_name(),
            )
            .await?;
        } else if matches!(action, BrowserAction::Navigate { .. })
            && self.local_chrome_origin.is_some()
        {
            self.document().await?;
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
                screenshot_mime_type: None,
                diagnostics_delta: self.cdp.drain_diagnostics_delta(),
                awaiting_human: true,
            });
        }
        let mut snapshot_out = None;
        let mut screenshot_out = None;
        let mut screenshot_mime_out = None;
        let mut awaiting_human = false;

        let summary = match action {
            BrowserAction::Navigate { url } => {
                let normalized_url = normalize_browser_url(url);
                let url = normalized_url.as_str();
                match self
                    .policy_snapshot()
                    .evaluate_url(url)
                    .map_err(|e| e.to_string())?
                {
                    SiteAccessDecision::Deny { reason } => return Err(reason),
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        let target_origin = origin_label(url);
                        let decision = approval
                            .request_approval(BrowserApprovalPrompt {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                tab_id: req.tab_id.clone(),
                                action_kind: action.kind_name().to_owned(),
                                reason,
                                origin: target_origin.clone(),
                                can_persist: false,
                                hard_high_risk: true,
                            })
                            .await?;
                        if decision == BrowserApprovalOutcome::Deny {
                            return Err("用户拒绝访问该站点".to_owned());
                        }
                        if let Some(orig) = target_origin {
                            self.approved_confirmation_origins.lock().await.insert(orig);
                        }
                        if self.local_chrome_origin.is_some() {
                            self.document().await?;
                        }
                    }
                    SiteAccessDecision::Allow => {}
                }
                let prev_doc = self.document().await.ok();
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call("Page.navigate", json!({ "url": url }))
                    .await
                    .map_err(|e| e.to_string())?;
                *self.current_url.lock().await = url.to_owned();
                self.wait_for_navigation_settled(url, prev_doc.as_ref())
                    .await;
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
                let subframes = self.collect_subframe_ax_trees().await;
                let (controls, limited) = self.dom_controls(&document).await;
                self.require_document(&document).await?;
                let title = self.current_title.lock().await.clone();
                let pruned = prune_with_subframes(
                    &raw,
                    &subframes,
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
                match self
                    .policy_snapshot()
                    .evaluate_url(entry_url)
                    .map_err(|e| e.to_string())?
                {
                    SiteAccessDecision::Deny { reason } => return Err(reason),
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        let target_origin = origin_label(entry_url);
                        let decision = approval
                            .request_approval(BrowserApprovalPrompt {
                                thread_id: req.thread_id.clone(),
                                run_id: req.run_id.clone(),
                                tab_id: req.tab_id.clone(),
                                action_kind: action.kind_name().to_owned(),
                                reason,
                                origin: target_origin.clone(),
                                can_persist: false,
                                hard_high_risk: true,
                            })
                            .await?;
                        if decision == BrowserApprovalOutcome::Deny {
                            return Err("用户拒绝导航至该历史页面".to_owned());
                        }
                        if let Some(orig) = target_origin {
                            self.approved_confirmation_origins.lock().await.insert(orig);
                        }
                    }
                    SiteAccessDecision::Allow => {}
                }
                let prev_doc = self.document().await.ok();
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call(
                        "Page.navigateToHistoryEntry",
                        json!({ "entryId": entry_id }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                self.wait_for_navigation_settled(entry_url, prev_doc.as_ref())
                    .await;
                if want_back {
                    "已后退一页".into()
                } else {
                    "已前进一页".into()
                }
            }
            BrowserAction::Reload => {
                let prev_doc = self.document().await.ok();
                let current = prev_doc
                    .as_ref()
                    .map(|d| d.url.clone())
                    .unwrap_or_else(|| "about:blank".to_owned());
                *self.last_snapshot.lock().await = None;
                self.cdp
                    .call("Page.reload", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                self.wait_for_navigation_settled(&current, prev_doc.as_ref())
                    .await;
                "已重新加载当前页面".into()
            }
            BrowserAction::Screenshot {
                full_page,
                clip,
                ref_id,
            } => {
                let document = if self.local_chrome_origin.is_some() {
                    Some(self.document().await?)
                } else {
                    None
                };
                let effective_clip: Option<[f64; 4]> = if let Some(reference) = ref_id.as_deref() {
                    let target = self.resolve_ref(reference, req).await?;
                    drop(
                        self.cdp
                            .call(
                                "DOM.scrollIntoViewIfNeeded",
                                json!({ "backendNodeId": target.id }),
                            )
                            .await,
                    );
                    let bm = self
                        .cdp
                        .call("DOM.getBoxModel", json!({ "backendNodeId": target.id }))
                        .await
                        .map_err(|e| e.to_string())?;
                    let r = extract_quad_rect(&bm)
                        .ok_or_else(|| format!("元素 {reference} 没有可见边界，无法局部截图"))?;
                    // Chromium's `DOM.getBoxModel` already returns coordinates in root-frame CSS
                    // viewport space for same-process iframes (`kTraverseDocumentBoundaries`).
                    Some([
                        f64::from(r[0]),
                        f64::from(r[1]),
                        f64::from(r[2]),
                        f64::from(r[3]),
                    ])
                } else {
                    *clip
                };
                let mut params = json!({ "format": "png", "captureBeyondViewport": full_page });
                if let Some([x, y, w, h]) = effective_clip {
                    if !x.is_finite()
                        || !y.is_finite()
                        || !w.is_finite()
                        || !h.is_finite()
                        || w <= 0.0
                        || h <= 0.0
                    {
                        return Err(
                            "screenshot clip 必须为正宽高的有限数值 [x, y, width, height]".into(),
                        );
                    }
                    params["clip"] = json!({
                        "x": x.max(0.0),
                        "y": y.max(0.0),
                        "width": w,
                        "height": h,
                        "scale": 1.0,
                    });
                }
                let res = self
                    .cdp
                    .call("Page.captureScreenshot", params.clone())
                    .await
                    .map_err(|e| e.to_string())?;
                if let Some(document) = &document {
                    self.require_document(document).await?;
                }
                let mut b64 = res
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Page.captureScreenshot missing `data` field".to_owned())?
                    .to_owned();
                let mut mime_type = "image/png".to_owned();
                const MAX_B64_SCREENSHOT_CHARS: usize = 3_200_000;
                if b64.len() > MAX_B64_SCREENSHOT_CHARS {
                    let mut jpeg_params = params;
                    jpeg_params["format"] = json!("jpeg");
                    jpeg_params["quality"] = json!(78);
                    if let Ok(jres) = self.cdp.call("Page.captureScreenshot", jpeg_params).await
                        && let Some(jb64) = jres.get("data").and_then(Value::as_str)
                        && jb64.len() < b64.len()
                    {
                        b64 = jb64.to_owned();
                        mime_type = "image/jpeg".to_owned();
                    }
                }
                let approx_len = b64.len();
                screenshot_out = Some(b64);
                screenshot_mime_out = Some(mime_type);
                format!("captured screenshot ({approx_len} base64 chars)")
            }
            BrowserAction::Click {
                ref_id,
                coordinate,
                force,
                pointer,
            } => {
                let point = if let Some(reference) = ref_id {
                    self.pointer_target_with_options(reference, req, *force)
                        .await?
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
            BrowserAction::DoubleClick {
                ref_id,
                force,
                pointer,
            } => {
                let point = self
                    .pointer_target_with_options(ref_id, req, *force)
                    .await?;
                self.mouse_click(point, 1, pointer).await?;
                if !self.cdp.dialog_open() {
                    let again = self
                        .pointer_target_with_options(ref_id, req, *force)
                        .await?;
                    if (again.0 - point.0).abs() > 3.0 || (again.1 - point.1).abs() > 3.0 {
                        return Err("双击期间目标移动，请重新观察".into());
                    }
                    self.mouse_click(again, 2, pointer).await?;
                }
                format!("双击 {ref_id}")
            }
            BrowserAction::TripleClick {
                ref_id,
                coordinate,
                force,
                pointer,
            } => {
                let point = if let Some(reference) = ref_id {
                    self.pointer_target_with_options(reference, req, *force)
                        .await?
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
            BrowserAction::Hover { ref_id, force } => {
                let (x, y) = self
                    .pointer_target_with_options(ref_id, req, *force)
                    .await?;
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
                selector_state,
                url_pattern,
                load_state,
                duration_ms,
                timeout_ms,
            } => {
                self.wait_for_page(
                    text.as_deref(),
                    selector.as_deref(),
                    *selector_state,
                    url_pattern.as_deref(),
                    *load_state,
                    *duration_ms,
                    *timeout_ms,
                )
                .await?
            }
            BrowserAction::ExpectNavigation {
                url_pattern,
                timeout_ms,
            } => {
                self.wait_for_navigation_expect(url_pattern.as_deref(), *timeout_ms)
                    .await?
            }
            BrowserAction::WaitForDownload {
                timeout_ms,
                save_to,
            } => {
                let already_done: Vec<String> = self
                    .cdp
                    .list_downloads()
                    .into_iter()
                    .filter(|d| matches!(d.state.as_str(), "completed" | "canceled"))
                    .map(|d| d.guid)
                    .collect();
                let entry = self
                    .cdp
                    .wait_for_download(&already_done, *timeout_ms)
                    .await?;
                if entry.state == "canceled" {
                    return Err(format!("下载已取消：{}", entry.suggested_filename));
                }
                let mut final_path = entry.saved_path.clone();
                if let (Some(src), Some(target_rel)) =
                    (entry.saved_path.as_deref(), save_to.as_deref())
                {
                    let root = req
                        .workspace_root
                        .as_deref()
                        .ok_or_else(|| "当前会话未绑定工作区根目录，拒绝保存下载文件".to_owned())?;
                    let dest = validate_workspace_write_path(Path::new(target_rel), root)?;
                    if let Some(parent) = dest.parent() {
                        std::fs::create_dir_all(parent)
                            .map_err(|e| format!("无法创建下载目标目录：{e}"))?;
                    }
                    std::fs::copy(src, &dest)
                        .map_err(|e| format!("复制已下载文件到工作区失败：{e}"))?;
                    final_path = Some(dest.to_string_lossy().into_owned());
                }
                serde_json::to_string(&json!({
                    "guid": entry.guid,
                    "suggestedFilename": entry.suggested_filename,
                    "bytes": entry.received_bytes.max(entry.total_bytes),
                    "savedPath": final_path,
                }))
                .unwrap_or_else(|_| format!("downloaded {}", entry.suggested_filename))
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
                direction,
                amount,
            } => {
                let explicit_deltas = delta_x.unwrap_or(0.0).abs() > f64::EPSILON
                    || delta_y.unwrap_or(0.0).abs() > f64::EPSILON
                    || (direction.is_none() && (delta_x.is_some() || delta_y.is_some()));
                let (dx, dy) = if explicit_deltas {
                    (delta_x.unwrap_or_default(), delta_y.unwrap_or_default())
                } else if let Some(dir) = direction.as_deref() {
                    let raw_amount = amount.unwrap_or(3.0);
                    if !raw_amount.is_finite() || raw_amount <= 0.0 {
                        return Err("滚动倍率 amount 必须为正数".into());
                    }
                    let px = raw_amount.clamp(0.5, 50.0) * 120.0;
                    match dir.trim().to_ascii_lowercase().as_str() {
                        "up" => (0.0, -px),
                        "down" => (0.0, px),
                        "left" => (-px, 0.0),
                        "right" => (px, 0.0),
                        other => {
                            return Err(format!(
                                "不支持的滚动方向 `{other}`，请使用 up/down/left/right 或 delta_x/delta_y"
                            ));
                        }
                    }
                } else {
                    return Err("滚动需要 delta_x/delta_y 或 direction".into());
                };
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
            BrowserAction::UploadFile { ref_id, paths } => {
                if paths.is_empty() {
                    return Err("upload_file 需要至少一个本地文件路径".into());
                }
                let root = req
                    .workspace_root
                    .as_deref()
                    .ok_or_else(|| "当前会话未绑定工作区根目录，拒绝上传本地文件".to_owned())?;
                let mut validated = Vec::with_capacity(paths.len());
                for p in paths {
                    let candidate = if Path::new(p).is_absolute() {
                        PathBuf::from(p)
                    } else {
                        root.join(p)
                    };
                    let canonical = SitePolicy::validate_upload_path(root, &candidate)
                        .map_err(|e| e.to_string())?;
                    validated.push(canonical.to_string_lossy().into_owned());
                }
                let target = self.resolve_ref(ref_id, req).await?;
                let page_origin = origin_label(&target.document.url);
                let paths_preview = validated.join(", ");
                let decision = approval
                    .request_approval(BrowserApprovalPrompt {
                        thread_id: req.thread_id.clone(),
                        run_id: req.run_id.clone(),
                        tab_id: req.tab_id.clone(),
                        action_kind: action.kind_name().to_owned(),
                        reason: format!(
                            "向站点 {} 上传 {} 个本地文件需要确认：{}",
                            page_origin.as_deref().unwrap_or(&target.document.url),
                            validated.len(),
                            paths_preview
                        ),
                        origin: page_origin,
                        can_persist: false,
                        hard_high_risk: true,
                    })
                    .await?;
                if decision == BrowserApprovalOutcome::Deny {
                    return Err("用户拒绝了网页文件上传".into());
                }
                self.require_document(&target.document).await?;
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
                let live_doc = self.document().await?;
                let page_origin = origin_label(&live_doc.url);
                let normalized = expression.split_whitespace().collect::<Vec<_>>().join(" ");
                let total_chars = expression.chars().count();
                let snippet: String = normalized.chars().take(120).collect();
                let trunc_note = if normalized.chars().count() > 120 {
                    format!("（共 {total_chars} 字符，已截断前 120 字符）")
                } else {
                    format!("（共 {total_chars} 字符）")
                };
                let decision = approval
                    .request_approval(BrowserApprovalPrompt {
                        thread_id: req.thread_id.clone(),
                        run_id: req.run_id.clone(),
                        tab_id: req.tab_id.clone(),
                        action_kind: action.kind_name().to_owned(),
                        reason: format!(
                            "在站点 {} 执行自定义 JS 表达式{trunc_note}需要确认：`{snippet}`",
                            page_origin.as_deref().unwrap_or(&live_doc.url)
                        ),
                        origin: page_origin,
                        can_persist: true,
                        hard_high_risk: false,
                    })
                    .await?;
                if decision == BrowserApprovalOutcome::Deny {
                    return Err("用户拒绝了 browser_eval 执行".to_owned());
                }
                self.require_document(&live_doc).await?;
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
            BrowserAction::GetText { max_chars } => {
                let payload = self.extract_page_text_inner(*max_chars).await?;
                serde_json::to_string(&payload).unwrap_or_default()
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
            screenshot_mime_type: screenshot_mime_out,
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

    async fn wait_for_navigation_settled(
        &self,
        target_url: &str,
        prev_doc: Option<&DocumentVersion>,
    ) {
        let want_non_blank = !target_url.eq_ignore_ascii_case("about:blank");
        let prev_epoch = prev_doc.map(|d| d.epoch);
        let prev_loader = prev_doc.map(|d| d.loader_id.as_str());
        for iter in 0..60 {
            if self.cdp.dialog_open() || self.is_kill_switch_tripped() {
                break;
            }
            // Wait while a main-frame navigation is still pending, or during the first ~300ms
            // while the renderer has not yet swapped loader/epoch so we do not immediately exit on
            // the outgoing document's stale `readyState === "complete"`.
            let still_previous_doc = if iter < 6
                && let (Some(pe), Some(pl)) = (prev_epoch, prev_loader)
                && let Ok(live) = self.document().await
            {
                live.epoch == pe && live.loader_id == pl
            } else {
                false
            };
            if self.cdp.main_frame_navigation_pending() || still_previous_doc {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                continue;
            }
            let expr = "JSON.stringify({ready: document.readyState, href: location.href, title: document.title})";
            let Some(ctx_id) = self.isolated_world_context_id("pigcode-nav-wait").await else {
                if iter < 20 {
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
                break;
            };
            let eval_params =
                json!({ "expression": expr, "contextId": ctx_id, "returnByValue": true });
            let eval = match self.cdp.call("Runtime.evaluate", eval_params).await {
                Ok(v) => v,
                Err(_) if iter < 40 => {
                    // Execution context is transiently destroyed mid-navigation; retry cleanly.
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                    continue;
                }
                Err(_) => break,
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
                if !href.is_empty() && !href.eq_ignore_ascii_case("about:blank") {
                    *self.current_url.lock().await = href.to_owned();
                }
                let non_blank_ok = !want_non_blank
                    || (!href.is_empty() && !href.eq_ignore_ascii_case("about:blank"));
                if non_blank_ok && matches!(ready, "complete" | "interactive") {
                    break;
                }
            } else {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    pub(super) async fn isolated_world_context_id(&self, world_name: &str) -> Option<i64> {
        let tree = self.cdp.call("Page.getFrameTree", json!({})).await.ok()?;
        let frame_id = tree["frameTree"]["frame"]["id"]
            .as_str()
            .filter(|s| !s.is_empty())?;
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": frame_id, "worldName": world_name }),
            )
            .await
            .ok()?;
        world["executionContextId"].as_i64()
    }

    fn enforce_document_site_policy(&self, url: &str) -> Result<(), String> {
        if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
            return Ok(());
        }
        match self
            .policy_snapshot()
            .evaluate_url(url)
            .map_err(|e| e.to_string())?
        {
            SiteAccessDecision::Deny { reason } => Err(reason),
            SiteAccessDecision::Allow | SiteAccessDecision::RequireConfirmation { .. } => Ok(()),
        }
    }

    async fn enforce_document_site_policy_with_approval(
        &self,
        url: &str,
        req: &BrowserBatchRequest,
        approval: &dyn BrowserApprovalGate,
        action_kind: &str,
    ) -> Result<(), String> {
        if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
            return Ok(());
        }
        match self
            .policy_snapshot()
            .evaluate_url(url)
            .map_err(|e| e.to_string())?
        {
            SiteAccessDecision::Deny { reason } => Err(reason),
            SiteAccessDecision::Allow => Ok(()),
            SiteAccessDecision::RequireConfirmation { reason } => {
                let target_origin = origin_label(url);
                if let Some(orig) = &target_origin
                    && self
                        .approved_confirmation_origins
                        .lock()
                        .await
                        .contains(orig)
                {
                    return Ok(());
                }
                let decision = approval
                    .request_approval(BrowserApprovalPrompt {
                        thread_id: req.thread_id.clone(),
                        run_id: req.run_id.clone(),
                        tab_id: req.tab_id.clone(),
                        action_kind: action_kind.to_owned(),
                        reason,
                        origin: target_origin.clone(),
                        can_persist: false,
                        hard_high_risk: true,
                    })
                    .await?;
                if decision == BrowserApprovalOutcome::Deny {
                    return Err("用户拒绝在当前站点继续执行浏览器操作".to_owned());
                }
                if let Some(orig) = target_origin {
                    self.approved_confirmation_origins.lock().await.insert(orig);
                }
                Ok(())
            }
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
        self.enforce_document_site_policy(&url)?;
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
                frame_id: node.frame_id.clone(),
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
        self.pointer_target_with_options(r, req, false).await
    }

    async fn pointer_target_with_options(
        &self,
        r: &str,
        req: &BrowserBatchRequest,
        force: bool,
    ) -> Result<(f64, f64), String> {
        let target = self.resolve_ref(r, req).await?;
        let dom_id = target.id;
        // Try default scrollIntoViewIfNeeded first; if obscured (e.g. sticky header/footer) or
        // momentarily settling, retry with center & end scroll alignments before failing.
        let mut last_err = None;
        for attempt in 0..3u8 {
            if attempt == 0 {
                self.cdp
                    .call(
                        "DOM.scrollIntoViewIfNeeded",
                        json!({"backendNodeId":dom_id}),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
            } else {
                let block = if attempt == 1 { "center" } else { "end" };
                let target_frame = target
                    .frame_id
                    .as_deref()
                    .filter(|f| !f.is_empty())
                    .unwrap_or(target.document.frame_id.as_str());
                if let Ok(world) = self
                    .cdp
                    .call(
                        "Page.createIsolatedWorld",
                        json!({ "frameId": target_frame, "worldName": "pigcode-scroll" }),
                    )
                    .await
                    && let Some(ctx_id) = world["executionContextId"].as_i64()
                    && let Ok(resolved) = self
                        .cdp
                        .call(
                            "DOM.resolveNode",
                            json!({
                                "backendNodeId": dom_id,
                                "executionContextId": ctx_id,
                                "objectGroup": "pigcode-scroll",
                            }),
                        )
                        .await
                    && let Some(obj_id) = resolved["object"]["objectId"].as_str()
                {
                    let scroll_fn = format!(
                        "function() {{ try {{ this.scrollIntoView({{ block: '{block}', inline: 'center', behavior: 'instant' }}); }} catch (_) {{}} }}"
                    );
                    drop(
                        self.cdp
                            .call(
                                "Runtime.callFunctionOn",
                                json!({
                                    "objectId": obj_id,
                                    "functionDeclaration": scroll_fn,
                                    "returnByValue": true,
                                }),
                            )
                            .await,
                    );
                    if !self.cdp.dialog_open() {
                        drop(
                            self.cdp
                                .call("Runtime.releaseObject", json!({ "objectId": obj_id }))
                                .await,
                        );
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            }
            let box_model = self
                .cdp
                .call("DOM.getBoxModel", json!({"backendNodeId":dom_id}))
                .await
                .map_err(|e| e.to_string())?;
            // Chromium's `DOM.getBoxModel` already projects same-process iframe quads into root
            // viewport CSS coordinates (`LocalToAbsoluteQuad(kTraverseDocumentBoundaries)`), so we
            // must not add the parent `<iframe>` owner offset a second time.
            if let Some(rect) = extract_quad_rect(&box_model) {
                self.emit_highlight(Some(rect), Some(r.to_owned()));
            }
            let (cx, cy) =
                extract_quad_center(&box_model).ok_or_else(|| format!("元素 {r} 没有可见边界"))?;
            match self.checked_click_point(r, &target, (cx, cy), force).await {
                Ok(pt) => return Ok(pt),
                Err(err)
                    if !force
                        && attempt < 2
                        && (err.contains("被其他元素遮挡")
                            || err.contains("点击点不在可见视口内")) =>
                {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }
        Err(last_err.unwrap_or_else(|| format!("无法定位元素引用 `{r}`")))
    }

    async fn checked_click_point(
        &self,
        reference: &str,
        target: &ResolvedRef,
        (x, y): (f64, f64),
        force: bool,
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
        if force {
            self.verify_force_click_topmost_safe(&target.document, point)
                .await?;
        } else {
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
                        "元素引用 `{reference}` 的点击点被其他元素遮挡或控件已变化，未投递鼠标事件，请重新观察（如确认需强制点击可传 force: true）"
                    ));
                }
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

fn has_explicit_url_scheme(raw: &str) -> bool {
    let prefix = raw.split(['/', '?', '#']).next().unwrap_or("");
    let Some((scheme, after_colon)) = prefix.split_once(':') else {
        return false;
    };
    let mut chars = scheme.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
    {
        return false;
    }
    if raw[scheme.len()..].starts_with("://") {
        return true;
    }
    // Distinguish `localhost:3000` / `example.com:8080/path` / `app.local:5173` (host:port)
    // from scheme-only URLs like `about:blank`, `javascript:alert(1)`, `data:text/html,...`.
    if !after_colon.is_empty()
        && after_colon.parse::<u16>().is_ok()
        && (scheme.eq_ignore_ascii_case("localhost") || scheme.contains('.'))
    {
        return false;
    }
    true
}

pub fn normalize_browser_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || has_explicit_url_scheme(trimmed) {
        return trimmed.to_owned();
    }
    let host_part = trimmed.split(['/', '?', '#']).next().unwrap_or(trimmed);
    let host_only = if host_part.starts_with('[') {
        host_part
            .find(']')
            .map_or(host_part, |end| &host_part[..=end])
    } else {
        host_part.split(':').next().unwrap_or(host_part)
    };
    let scheme = if host_only.eq_ignore_ascii_case("localhost")
        || host_only == "127.0.0.1"
        || host_only == "[::1]"
        || host_only.ends_with(".local")
    {
        "http://"
    } else {
        "https://"
    };
    format!("{scheme}{trimmed}")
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

fn origin_label(raw_url: &str) -> Option<String> {
    crate::profile::BrowserSitePermissionsStore::normalize_origin(raw_url)
}

fn private_upload_stage_dir() -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("pigcode-browser-uploads-{}", std::process::id()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
        match std::fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(format!("无法创建私有上传暂存目录：{e}")),
        }
        let meta =
            std::fs::symlink_metadata(&dir).map_err(|e| format!("无法校验上传暂存目录：{e}"))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err("上传暂存目录被符号链接篡改，已拒绝写入".into());
        }
        if meta.uid() != rustix::process::geteuid().as_raw() {
            return Err("上传暂存目录不属于当前用户，已拒绝写入".into());
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("无法收紧上传暂存目录权限：{e}"))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(&dir).map_err(|e| format!("无法创建上传暂存目录：{e}"))?;
    }
    // Prune stale staged uploads older than 5 minutes so temp files never accumulate indefinitely.
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let now = std::time::SystemTime::now();
        for entry in entries.flatten() {
            let path = entry.path();
            if let Ok(meta) = std::fs::symlink_metadata(&path)
                && meta.is_file()
                && meta
                    .modified()
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .is_some_and(|age| age > std::time::Duration::from_secs(300))
            {
                drop(std::fs::remove_file(&path));
            }
        }
    }
    Ok(dir)
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("无法创建私有暂存图片：{e}"))?;
    file.write_all(bytes)
        .map_err(|e| format!("无法写入私有暂存图片：{e}"))?;
    Ok(())
}

/// Validates that a destination file path stays strictly within `workspace_root` (preventing `..`
/// or symlink traversal — including leaf/dangling symlinks — outside the workspace when saving
/// downloaded files/media/recordings).
pub fn validate_workspace_write_path(
    target: &Path,
    workspace_root: &Path,
) -> Result<PathBuf, String> {
    let canonical_root = crate::profile::strip_windows_verbatim_prefix(
        workspace_root
            .canonicalize()
            .map_err(|e| format!("无法解析工作区根目录：{e}"))?,
    );
    let clean_target = crate::profile::strip_windows_verbatim_prefix(target.to_path_buf());
    let joined = if clean_target.is_absolute() {
        clean_target
    } else {
        canonical_root.join(&clean_target)
    };
    let mut normalized = PathBuf::new();
    for comp in joined.components() {
        use std::path::Component;
        match comp {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    return Err("保存路径不允许越出工作区根目录".into());
                }
            }
            other => normalized.push(other),
        }
    }
    if !normalized.starts_with(&canonical_root) || normalized == canonical_root {
        return Err(format!(
            "安全策略拒绝写入工作区外路径：{}",
            target.display()
        ));
    }
    // Walk every relative segment beneath `canonical_root` with `symlink_metadata` so neither
    // intermediate directories nor the leaf file (including dangling symlinks) can point outside.
    let rel = normalized
        .strip_prefix(&canonical_root)
        .map_err(|_| "保存路径不允许越出工作区根目录".to_owned())?;
    let mut cursor = canonical_root.clone();
    for comp in rel.components() {
        cursor.push(comp);
        match std::fs::symlink_metadata(&cursor) {
            Ok(meta) => {
                if meta.file_type().is_symlink() {
                    return Err("目标路径或其上级包含符号链接，已拒绝写入".into());
                }
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                break;
            }
            Err(err) => return Err(format!("无法校验目标路径安全性：{err}")),
        }
    }
    Ok(normalized)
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
            workspace_root: None,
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
                    force: false,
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
            force: false,
        };
        let report = runner.run_batch(fixture_batch(vec![double.clone()])).await;
        assert!(report.completed);
        assert_eq!(mock.clicks.load(Ordering::SeqCst), 2);
        mock.obscured.store(true, Ordering::SeqCst);
        for action in [
            double,
            BrowserAction::Hover {
                ref_id: reference.clone(),
                force: false,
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
            force: false,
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
                force: false,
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

    #[test]
    fn normalize_browser_url_handles_host_port_without_scheme() {
        assert_eq!(
            normalize_browser_url("localhost:3000"),
            "http://localhost:3000"
        );
        assert_eq!(
            normalize_browser_url("127.0.0.1:8080/api"),
            "http://127.0.0.1:8080/api"
        );
        assert_eq!(
            normalize_browser_url("app.local:5173/dashboard"),
            "http://app.local:5173/dashboard"
        );
        assert_eq!(
            normalize_browser_url("[::1]:8080/health"),
            "http://[::1]:8080/health"
        );
        assert_eq!(
            normalize_browser_url("example.com:8443/app"),
            "https://example.com:8443/app"
        );
        assert_eq!(normalize_browser_url("about:blank"), "about:blank");
        assert_eq!(
            normalize_browser_url("javascript:alert(1)"),
            "javascript:alert(1)"
        );
        assert_eq!(
            normalize_browser_url("file:///tmp/demo.html"),
            "file:///tmp/demo.html"
        );
    }
}
