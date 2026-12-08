//! Supplements the main frame's AX tree with observable, pointer-operated DOM controls.

use std::collections::HashSet;

use futures_util::{StreamExt, stream};
use serde_json::{Value, json};

use super::{BrowserRunner, DocumentVersion};
use crate::ax_prune::DomControl;

const GROUP: &str = "pigcode-dom-controls";
const DISCOVER: &str = include_str!("discover_controls.js");

impl BrowserRunner {
    pub(super) async fn dom_controls(&self, doc: &DocumentVersion) -> (Vec<DomControl>, bool) {
        let scan = self.scan_dom_controls(doc).await;
        // Handles from both worlds belong to this observation, including on failure.
        if !self.cdp.dialog_open() {
            drop(
                self.cdp
                    .call("Runtime.releaseObjectGroup", json!({"objectGroup":GROUP}))
                    .await,
            );
        }
        scan.unwrap_or_else(|error| {
            tracing::debug!(%error, "DOM controls unavailable for this AX observation");
            (Vec::new(), true)
        })
    }

    async fn scan_dom_controls(
        &self,
        doc: &DocumentVersion,
    ) -> Result<(Vec<DomControl>, bool), String> {
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({
                    "frameId":doc.frame_id,"worldName":GROUP
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let context = world["executionContextId"]
            .as_i64()
            .ok_or("缺少 DOM 观察上下文")?;
        // JS handlers registered with addEventListener are private to their world.
        // Ask Chromium for the click targets, then inspect their DOM in isolation.
        let (listeners, limited) = self.click_listener_ids().await.unwrap_or_else(|error| {
            tracing::debug!(%error, "Click listener inspection unavailable");
            (Vec::new(), true)
        });
        let arguments = stream::iter(listeners)
            .map(|id| async move {
                let resolved = self
                    .cdp
                    .call(
                        "DOM.resolveNode",
                        json!({
                            "backendNodeId":id,"executionContextId":context,"objectGroup":GROUP
                        }),
                    )
                    .await
                    .ok()?;
                Some(json!({"objectId":resolved["object"]["objectId"].as_str()?}))
            })
            .buffered(8)
            .filter_map(std::future::ready)
            .collect::<Vec<_>>()
            .await;
        let response=self.cdp.call("Runtime.callFunctionOn",json!({
            "executionContextId":context,"objectGroup":GROUP,"arguments":arguments,
            "functionDeclaration":DISCOVER,"serializationOptions":{
                "serialization":"deep","maxDepth":3,"additionalParameters":{"maxNodeDepth":0}
            }
        })).await.map_err(|e|e.to_string())?;
        let rows = response["result"]["deepSerializedValue"]["value"]
            .as_array()
            .ok_or("浏览器未返回 DOM 控件观察结果")?;
        let (scan_limit, rows) = rows.split_first().ok_or("DOM 控件观察结果不完整")?;
        let scan_limit = scan_limit["value"]
            .as_bool()
            .ok_or("DOM 控件观察结果格式无效")?;
        let mut controls = Vec::with_capacity(rows.len());
        for row in rows {
            let fields = row["value"].as_array().ok_or("DOM 控件记录缺少字段")?;
            let [element, control, name, disabled, checked] = fields.as_slice() else {
                return Err("DOM 控件记录格式无效".into());
            };
            // Deep DOM serialization supplies backend identity without selectors or DOM attributes.
            let node_id =
                |node: &Value| node["value"]["backendNodeId"].as_i64().filter(|id| *id > 0);
            let target = node_id(element).ok_or("缺少可点击元素的 DOM 身份")?;
            let checkbox = if control["type"] == "null" {
                None
            } else {
                Some(node_id(control).ok_or("缺少标签关联控件的 DOM 身份")?)
            };
            controls.push(DomControl {
                target,
                checkbox,
                name: name["value"].as_str().ok_or("缺少控件名称")?.into(),
                disabled: disabled["value"].as_bool().ok_or("缺少可用状态")?,
                checked: checkbox
                    .map(|_| checked["value"].as_bool().ok_or("缺少复选框状态"))
                    .transpose()?,
            });
        }
        Ok((controls, limited || scan_limit))
    }

    async fn click_listener_ids(&self) -> Result<(Vec<i64>, bool), String> {
        const LIMIT: usize = 256;
        let root = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({"expression":"document","objectGroup":GROUP}),
            )
            .await
            .map_err(|e| e.to_string())?;
        let object = root["result"]["objectId"]
            .as_str()
            .ok_or("缺少页面文档对象")?;
        let events = self
            .cdp
            .call(
                "DOMDebugger.getEventListeners",
                json!({"objectId":object,"depth":-1,"pierce":false}),
            )
            .await
            .map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        let mut ids = Vec::new();
        for event in events["listeners"].as_array().into_iter().flatten() {
            if event["type"] == "click"
                && let Some(id) = event["backendNodeId"].as_i64()
                && seen.insert(id)
            {
                if ids.len() == LIMIT {
                    return Ok((ids, true));
                }
                ids.push(id);
            }
        }
        Ok((ids, false))
    }
}
