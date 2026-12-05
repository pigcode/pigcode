//! `builtin:browser-use` multi-step batch runner (`browser_run`) over zero-port [`CdpSession`].
//!
//! Automatically attaches per-step Console/Network diagnostic deltas to every action result,
//! enforces [`SitePolicy`] + [`BrowserApprovalGate`], and supports `request_human` handoff.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::ax_prune::{DEFAULT_MAX_AX_BYTES, PrunedAxSnapshot, prune_cdp_ax_tree};
use crate::cdp::{CdpSession, DiagnosticsDelta};
use crate::profile::{SiteAccessDecision, SitePolicy};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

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
    },
    Screenshot {
        #[serde(default)]
        full_page: bool,
    },
    Click {
        /// Deterministic short ARIA reference (`e1..eN`) from the latest `Snapshot`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ref_id: Option<String>,
        /// Fallback viewport coordinates for Canvas/WebGL controls without ARIA nodes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        coordinate: Option<[f64; 2]>,
    },
    Type {
        ref_id: String,
        text: String,
        #[serde(default)]
        press_enter: bool,
    },
    PressKey {
        key: String,
    },
    Scroll {
        delta_x: f64,
        delta_y: f64,
    },
    Eval {
        expression: String,
    },
    RequestHuman {
        reason: String,
    },
}

const fn default_ax_budget() -> usize {
    DEFAULT_MAX_AX_BYTES
}

impl BrowserAction {
    #[must_use]
    pub const fn kind_name(&self) -> &'static str {
        match self {
            Self::Navigate { .. } => "browser_navigate",
            Self::Snapshot { .. } => "browser_snapshot",
            Self::Screenshot { .. } => "browser_screenshot",
            Self::Click { .. } => "browser_click",
            Self::Type { .. } => "browser_type",
            Self::PressKey { .. } => "browser_press_key",
            Self::Scroll { .. } => "browser_scroll",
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

/// Aggregated result of executing a [`BrowserBatchRequest`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserBatchReport {
    pub tab_id: String,
    pub completed: bool,
    pub awaiting_human: bool,
    pub steps: Vec<BrowserStepResult>,
}

/// Optional callback emitted before Agent clicks/types so Desktop can render a zero-DOM-pollution
/// Rune GPU highlight box around the active element.
pub type TargetHighlightSink = Arc<dyn Fn(Option<[f32; 4]>, Option<String>) + Send + Sync>;

/// Drives a single CEF tab via zero-port [`CdpSession`] with ref resolution and policy enforcement.
pub struct BrowserRunner {
    cdp: Arc<CdpSession>,
    policy: SitePolicy,
    approval_gate: Arc<dyn BrowserApprovalGate>,
    highlight_sink: Option<TargetHighlightSink>,
    last_snapshot: Arc<Mutex<Option<PrunedAxSnapshot>>>,
    current_url: Arc<Mutex<String>>,
    current_title: Arc<Mutex<String>>,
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
            last_snapshot: Arc::new(Mutex::new(None)),
            current_url: Arc::new(Mutex::new("about:blank".to_owned())),
            current_title: Arc::new(Mutex::new(String::new())),
        }
    }

    #[must_use]
    pub fn with_highlight_sink(mut self, sink: TargetHighlightSink) -> Self {
        self.highlight_sink = Some(sink);
        self
    }

    fn emit_highlight(&self, rect: Option<[f32; 4]>, label: Option<String>) {
        if let Some(cb) = &self.highlight_sink {
            cb(rect, label);
        }
    }

    pub async fn run_batch(&self, req: BrowserBatchRequest) -> BrowserBatchReport {
        let mut steps = Vec::with_capacity(req.actions.len());
        let mut awaiting_human = false;
        let mut completed = true;

        for (index, action) in req.actions.iter().enumerate() {
            match self.execute_step(index, action, &req).await {
                Ok(step) => {
                    let pause = step.awaiting_human;
                    steps.push(step);
                    if pause {
                        awaiting_human = true;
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
        BrowserBatchReport {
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
    ) -> Result<BrowserStepResult, String> {
        let mut snapshot_out = None;
        let mut screenshot_out = None;
        let mut awaiting_human = false;

        let summary = match action {
            BrowserAction::Navigate { url } => {
                match self.policy.evaluate_url(url).map_err(|e| e.to_string())? {
                    SiteAccessDecision::Deny { reason } => return Err(reason),
                    SiteAccessDecision::RequireConfirmation { reason } => {
                        let decision = self
                            .approval_gate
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
                    }
                    SiteAccessDecision::Allow => {}
                }
                self.cdp
                    .call("Page.navigate", json!({ "url": url }))
                    .await
                    .map_err(|e| e.to_string())?;
                *self.current_url.lock().await = url.clone();
                self.wait_for_navigation_settled(url).await;
                format!("navigated to {url}")
            }
            BrowserAction::Snapshot { max_bytes } => {
                drop(self.cdp.call("Accessibility.enable", json!({})).await);
                let raw = self
                    .cdp
                    .call("Accessibility.getFullAXTree", json!({}))
                    .await
                    .map_err(|e| e.to_string())?;
                let url = self.current_url.lock().await.clone();
                let title = self.current_title.lock().await.clone();
                let pruned = prune_cdp_ax_tree(&raw, url, title, *max_bytes);
                let count = pruned.nodes.len();
                *self.last_snapshot.lock().await = Some(pruned.clone());
                snapshot_out = Some(pruned);
                format!("captured pruned ARIA snapshot ({count} nodes)")
            }
            BrowserAction::Screenshot { full_page } => {
                let res = self
                    .cdp
                    .call(
                        "Page.captureScreenshot",
                        json!({ "format": "png", "captureBeyondViewport": full_page }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                let b64 = res
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or_else(|| "Page.captureScreenshot missing `data` field".to_owned())?
                    .to_owned();
                let approx_len = b64.len();
                screenshot_out = Some(b64);
                format!("captured screenshot ({approx_len} base64 chars)")
            }
            BrowserAction::Click { ref_id, coordinate } => {
                let (x, y) = if let Some(r) = ref_id {
                    let dom_id = self.resolve_ref(r).await?;
                    self.cdp
                        .call(
                            "DOM.scrollIntoViewIfNeeded",
                            json!({ "backendNodeId": dom_id }),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    let box_model = self
                        .cdp
                        .call("DOM.getBoxModel", json!({ "backendNodeId": dom_id }))
                        .await
                        .map_err(|e| e.to_string())?;
                    if let Some(rect) = extract_quad_rect(&box_model) {
                        self.emit_highlight(Some(rect), Some(format!("Click {r}")));
                    }
                    extract_quad_center(&box_model)
                        .ok_or_else(|| format!("element `{r}` has no visible box model"))?
                } else if let Some([cx, cy]) = coordinate {
                    self.emit_highlight(
                        Some([
                            (*cx as f32 - 14.0).max(0.0),
                            (*cy as f32 - 14.0).max(0.0),
                            28.0,
                            28.0,
                        ]),
                        Some("Click".to_owned()),
                    );
                    (*cx, *cy)
                } else {
                    return Err("browser_click requires either `ref_id` or `coordinate`".to_owned());
                };

                self.cdp
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mousePressed", "x": x, "y": y, "button": "left", "clickCount": 1 }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                self.cdp
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseReleased", "x": x, "y": y, "button": "left", "clickCount": 1 }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("clicked ({x:.1}, {y:.1})")
            }
            BrowserAction::Type {
                ref_id,
                text,
                press_enter,
            } => {
                let dom_id = self.resolve_ref(ref_id).await?;
                if let Ok(bm) = self
                    .cdp
                    .call("DOM.getBoxModel", json!({ "backendNodeId": dom_id }))
                    .await
                    && let Some(rect) = extract_quad_rect(&bm)
                {
                    self.emit_highlight(Some(rect), Some(format!("Type {ref_id}")));
                }
                self.cdp
                    .call("DOM.focus", json!({ "backendNodeId": dom_id }))
                    .await
                    .map_err(|e| e.to_string())?;
                self.cdp
                    .call("Input.insertText", json!({ "text": text }))
                    .await
                    .map_err(|e| e.to_string())?;
                if *press_enter {
                    self.cdp
                        .call(
                            "Input.dispatchKeyEvent",
                            json!({ "type": "keyDown", "key": "Enter", "code": "Enter" }),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                    self.cdp
                        .call(
                            "Input.dispatchKeyEvent",
                            json!({ "type": "keyUp", "key": "Enter", "code": "Enter" }),
                        )
                        .await
                        .map_err(|e| e.to_string())?;
                }
                format!("typed into {ref_id}")
            }
            BrowserAction::PressKey { key } => {
                self.cdp
                    .call(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyDown", "key": key }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                self.cdp
                    .call(
                        "Input.dispatchKeyEvent",
                        json!({ "type": "keyUp", "key": key }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("pressed key `{key}`")
            }
            BrowserAction::Scroll { delta_x, delta_y } => {
                self.cdp
                    .call(
                        "Input.dispatchMouseEvent",
                        json!({ "type": "mouseWheel", "x": 100, "y": 100, "deltaX": delta_x, "deltaY": delta_y }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
                format!("scrolled ({delta_x}, {delta_y})")
            }
            BrowserAction::Eval { expression } => {
                let decision = self
                    .approval_gate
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
                        json!({ "expression": expression, "returnByValue": true }),
                    )
                    .await
                    .map_err(|e| e.to_string())?;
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

    async fn resolve_ref(&self, ref_id: &str) -> Result<i64, String> {
        let guard = self.last_snapshot.lock().await;
        let Some(snap) = guard.as_ref() else {
            return Err("请先执行 `browser_snapshot` 获取元素引用后再操作".to_owned());
        };
        snap.ref_to_dom_node
            .get(ref_id)
            .copied()
            .ok_or_else(|| format!("未在最新快照中找到元素引用 `{ref_id}`"))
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

    use super::*;
    use crate::cdp::CdpTransport;

    struct MockBrowserCdp {
        session: StdMutex<Option<Arc<CdpSession>>>,
    }

    impl CdpTransport for MockBrowserCdp {
        fn send_cdp_json(&self, utf8_json: &[u8]) -> Result<(), String> {
            let v: Value = serde_json::from_slice(utf8_json).map_err(|e| e.to_string())?;
            let id = v["id"].as_i64().unwrap() as i32;
            let method = v["method"].as_str().unwrap_or("");
            let sess = self.session.lock().unwrap().clone().unwrap();
            match method {
                "Page.navigate" => sess.handle_method_result(id, true, json!({ "frameId": "f1" })),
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
                    if v["params"]["type"] == "mouseReleased" {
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

    #[tokio::test]
    async fn batch_navigate_snapshot_click_surfaces_console_error_delta_and_pauses_on_human_handoff()
     {
        let transport = Arc::new(MockBrowserCdp {
            session: StdMutex::new(None),
        });
        let session = Arc::new(CdpSession::new(transport.clone()));
        *transport.session.lock().unwrap() = Some(session.clone());

        let runner = BrowserRunner::new(session, SitePolicy::default(), Arc::new(AllowAll));
        let report = runner
            .run_batch(BrowserBatchRequest {
                thread_id: "th_1".to_owned(),
                run_id: "run_1".to_owned(),
                tab_id: "tab_1".to_owned(),
                actions: vec![
                    BrowserAction::Navigate {
                        url: "http://localhost:3000".to_owned(),
                    },
                    BrowserAction::Snapshot {
                        max_bytes: DEFAULT_MAX_AX_BYTES,
                    },
                    BrowserAction::Click {
                        ref_id: Some("e1".to_owned()),
                        coordinate: None,
                    },
                    BrowserAction::RequestHuman {
                        reason: "请完成 2FA 验证".to_owned(),
                    },
                    BrowserAction::Navigate {
                        url: "http://localhost:3000/after".to_owned(),
                    },
                ],
            })
            .await;

        assert!(report.completed);
        assert!(report.awaiting_human);
        // Stopped right after RequestHuman; 5th action not yet run.
        assert_eq!(report.steps.len(), 4);
        assert_eq!(report.steps[2].diagnostics_delta.console_errors.len(), 1);
        assert!(
            report.steps[2].diagnostics_delta.console_errors[0]
                .message
                .contains("422")
        );
    }
}
