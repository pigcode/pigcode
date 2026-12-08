use std::time::Duration;

use serde_json::{Value, json};
use tokio::time::Instant;

use super::{
    BrowserAction, BrowserBatchRequest, BrowserClickOptions, BrowserRunner, DocumentVersion,
    LoadState, SelectorState,
};

// Form edits use fixed functions and CDP arguments. Wait predicates encode
// the requested text or selector as a JSON string literal.
const CONTROL_INFO: &str = r#"function(customButton = false) {
    const el = customButton ? this : this.closest('button,a,input,textarea,select,[role]') || this;
    return {
      password: el.matches('input[type=password]'),
      otp: el.getAttribute('autocomplete') === 'one-time-code',
      label: [el.getAttribute('aria-label'), el.getAttribute('name'), el.getAttribute('placeholder'),
              Array.from(el.labels || []).slice(0,8).map(label => label.innerText.slice(0,200)).join(' '),
              customButton || el.matches('button,a,[role=button]') ? el.innerText : '']
             .map(s => (s || '').slice(0,200)).join(' ')
    };
}"#;

const SELECT_OPTION: &str = r#"function(value) {
    if (!this.isConnected || !(this instanceof HTMLSelectElement) || this.matches(':disabled') || this.multiple)
        return '请选择启用的原生单选下拉框';
    if ((typeof this.checkVisibility === 'function' && !this.checkVisibility({visibilityProperty: true})) || this.closest('[inert],[aria-disabled="true"]'))
        return '控件当前不可见或处于禁用状态';
    const options = Array.from(this.options);
    const trimmed = String(value).trim();
    let candidates = options.filter(o => o.value === value);
    if (!candidates.length) candidates = options.filter(o => o.label === value);
    if (!candidates.length) candidates = options.filter(o => (o.label || '').trim() === trimmed || (o.text || '').trim() === trimmed || (o.value || '').trim() === trimmed);
    if (candidates.length !== 1 || candidates[0].matches(':disabled')) return '未找到唯一且可用的选项';
    if (this.selectedIndex === candidates[0].index) return true;
    this.selectedIndex = candidates[0].index;
    this.dispatchEvent(new Event('input', {bubbles:true}));
    this.dispatchEvent(new Event('change', {bubbles:true}));
    return this.selectedIndex === candidates[0].index || '控件未保留选项，请重新观察';
}"#;

const FILL_CONTROL: &str = r#"function(text) {
    if (!this.isConnected || this.matches(':disabled')) return '控件处于不可用状态';
    if ((typeof this.checkVisibility === 'function' && !this.checkVisibility({visibilityProperty: true})) || this.closest('[inert],[aria-disabled="true"]'))
        return '控件当前不可见或处于禁用状态';
    if (this instanceof HTMLInputElement && (this.type === 'checkbox' || this.type === 'radio')) {
        const want = ['true','1','yes','on','checked'].includes(String(text).trim().toLowerCase());
        if (this.checked === want) return true;
        this.checked = want;
        this.dispatchEvent(new Event('input', {bubbles:true}));
        this.dispatchEvent(new Event('change', {bubbles:true}));
        return this.checked === want || '复选/单选控件未保留状态，请重新观察';
    }
    if (this.isContentEditable) {
        this.focus();
        this.textContent = text;
        this.dispatchEvent(new InputEvent('input', {bubbles:true, data:text, inputType:'insertText'}));
        this.dispatchEvent(new Event('change', {bubbles:true}));
        return true;
    }
    if (this.readOnly || !(this instanceof HTMLTextAreaElement || (this instanceof HTMLInputElement &&
          ['text','search','tel','url','email','number','date','time','datetime-local','month','week','range','color'].includes(this.type))))
        return '请选择可编辑的普通文本框或表单控件';
    const proto = this instanceof HTMLTextAreaElement ? HTMLTextAreaElement.prototype : HTMLInputElement.prototype;
    if (this.value === text) return true;
    Object.getOwnPropertyDescriptor(proto, 'value').set.call(this,text);
    this.dispatchEvent(new Event('input', {bubbles:true}));
    this.dispatchEvent(new Event('change', {bubbles:true}));
    return this.value === text || '控件未保留输入，请重新观察';
}"#;

impl BrowserRunner {
    pub(super) async fn mouse_click(
        &self,
        (x, y): (f64, f64),
        count: u8,
        pointer: &BrowserClickOptions,
    ) -> Result<(), String> {
        let modifiers = super::keyboard::modifier_mask(&pointer.modifiers);
        for (kind, buttons) in [
            ("mousePressed", pointer.button.pressed_buttons()),
            ("mouseReleased", 0),
        ] {
            if self
                .cdp
                .input(
                    "Input.dispatchMouseEvent",
                    json!({"type":kind, "x":x, "y":y, "button":pointer.button, "buttons":buttons, "modifiers":modifiers, "clickCount":count}),
                )
                .await?
                .is_none()
            {
                break;
            }
        }
        Ok(())
    }

    async fn node_call(
        &self,
        node: i64,
        doc: &DocumentVersion,
        frame_id: Option<&str>,
        function: &str,
        args: Value,
        input: bool,
    ) -> Result<Option<Value>, String> {
        let target_frame = frame_id
            .filter(|f| !f.is_empty())
            .unwrap_or(doc.frame_id.as_str());
        let world = self
            .cdp
            .call(
                "Page.createIsolatedWorld",
                json!({ "frameId": target_frame, "worldName": "pigcode-interactions" }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let ctx_id = world["executionContextId"]
            .as_i64()
            .ok_or("缺少交互脚本隔离执行上下文")?;
        let resolved = self
            .cdp
            .call(
                "DOM.resolveNode",
                json!({
                    "backendNodeId": node,
                    "executionContextId": ctx_id,
                    "objectGroup": "pigcode-interactions",
                }),
            )
            .await
            .map_err(|e| e.to_string())?;
        let object = resolved["object"]["objectId"]
            .as_str()
            .ok_or("目标节点已失效，请重新观察")?;
        let result = async {
            self.require_document(doc).await?;
            let params = json!({
                "objectId": object,
                "functionDeclaration": function,
                "arguments": args,
                "returnByValue": true,
            });
            let reply = if input {
                self.cdp.input("Runtime.callFunctionOn", params).await?
            } else {
                Some(
                    self.cdp
                        .call("Runtime.callFunctionOn", params)
                        .await
                        .map_err(|e| e.to_string())?,
                )
            };
            match reply {
                None => Ok(None),
                Some(res) if res.get("exceptionDetails").is_some() => {
                    Err("页面控件无法执行该操作，请重新观察".to_owned())
                }
                Some(mut res) => Ok(Some(res["result"]["value"].take())),
            }
        }
        .await;
        // V8 cannot release a remote object while JS is suspended in a dialog.
        // A fresh document also releases the handles automatically.
        if !self.cdp.dialog_open() {
            drop(
                self.cdp
                    .call("Runtime.releaseObject", json!({"objectId":object}))
                    .await,
            );
        }
        result
    }

    pub(super) async fn set_form_control(
        &self,
        reference: &str,
        value: &str,
        select: bool,
        req: &BrowserBatchRequest,
    ) -> Result<(), String> {
        let limit = if select { 4096 } else { 32_000 };
        if value.chars().count() > limit {
            return Err(format!("表单参数超过 {limit} 个字符"));
        }
        let target = self.resolve_ref(reference, req).await?;
        // `fill` and `select` execute directly on the resolved DOM control via CDP rather than
        // dispatching a mouse click, so sticky headers or decorative overlays over the center
        // pixel must not block them. Best-effort scroll + highlight still keeps the preview clear.
        drop(
            self.cdp
                .call(
                    "DOM.scrollIntoViewIfNeeded",
                    json!({ "backendNodeId": target.id }),
                )
                .await,
        );
        if let Ok(bm) = self
            .cdp
            .call("DOM.getBoxModel", json!({ "backendNodeId": target.id }))
            .await
            && let Some(rect) = super::extract_quad_rect(&bm)
        {
            self.emit_highlight(
                Some(rect),
                Some(if select {
                    format!("Select {reference}")
                } else {
                    format!("Fill {reference}")
                }),
            );
        }
        let result = self
            .node_call(
                target.id,
                &target.document,
                target.frame_id.as_deref(),
                if select { SELECT_OPTION } else { FILL_CONTROL },
                json!([{"value":value}]),
                true,
            )
            .await?;
        match result {
            None | Some(Value::Bool(true)) => Ok(()),
            Some(value) => Err(value.as_str().unwrap_or("未能验证表单操作").to_owned()),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn wait_for_page(
        &self,
        text: Option<&str>,
        selector: Option<&str>,
        selector_state: Option<SelectorState>,
        url_pattern: Option<&str>,
        load_state: Option<LoadState>,
        duration: Option<u64>,
        timeout: u64,
    ) -> Result<String, String> {
        const MAX_MS: u64 = 30_000;
        let condition_count = usize::from(text.is_some())
            + usize::from(selector.is_some())
            + usize::from(url_pattern.is_some())
            + usize::from(load_state.is_some());
        if let Some(ms) = duration {
            if ms > MAX_MS || condition_count > 0 {
                return Err("定时等待范围为 0–30000 毫秒，须单独使用".into());
            }
            let doc = self.document().await?;
            let mut remaining = ms;
            while remaining > 0 {
                if self.is_kill_switch_tripped() {
                    return Err("全局急停已激活，已中止等待".into());
                }
                let slice = remaining.min(100);
                tokio::time::sleep(Duration::from_millis(slice)).await;
                remaining -= slice;
            }
            self.require_document(&doc).await?;
            return Ok("等待完成".into());
        }
        if condition_count != 1 || !(1..=MAX_MS).contains(&timeout) {
            return Err(
                "请指定一个等待条件（text / selector / url_pattern / load_state）及 1–30000 毫秒的 timeout_ms"
                    .into(),
            );
        }
        let until = Instant::now() + Duration::from_millis(timeout);
        if let Some(pattern) = url_pattern {
            let trimmed = pattern.trim();
            if trimmed.is_empty() || trimmed.chars().count() > 500 {
                return Err("url_pattern 须为 1–500 个字符".into());
            }
            let check = async {
                loop {
                    if self.is_kill_switch_tripped() {
                        return Err("全局急停已激活，已中止等待".to_owned());
                    }
                    let doc = self.document().await?;
                    if url_matches_pattern(&doc.url, trimmed) {
                        return Ok(format!("URL 已匹配 `{trimmed}`（{}）", doc.url));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            return tokio::time::timeout_at(until, check)
                .await
                .map_err(|_| format!("等待 URL 匹配 `{trimmed}` 超时"))?;
        }
        if let Some(state) = load_state {
            let expr = match state {
                LoadState::DomContentLoaded => {
                    "document.readyState === 'interactive' || document.readyState === 'complete'"
                }
                LoadState::Load => "document.readyState === 'complete'",
            };
            let check = async {
                loop {
                    if self.is_kill_switch_tripped() {
                        return Err("全局急停已激活，已中止等待".to_owned());
                    }
                    let Some(id) = self.isolated_world_context_id("pigcode-wait").await else {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        continue;
                    };
                    let params =
                        json!({ "expression": expr, "contextId": id, "returnByValue": true });
                    let res = self
                        .cdp
                        .call("Runtime.evaluate", params)
                        .await
                        .map_err(|e| e.to_string())?;
                    if res["result"]["value"] == true {
                        return Ok(format!("页面已达到加载状态 {state:?}"));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            };
            return tokio::time::timeout_at(until, check)
                .await
                .map_err(|_| format!("等待页面加载状态 {state:?} 超时"))?;
        }
        if text
            .or(selector)
            .is_none_or(|s| s.trim().is_empty() || s.chars().count() > 500)
        {
            return Err("text 或 selector 须为 1–500 个非空字符".into());
        }
        let expression = if let Some(text) = text {
            format!(
                "Boolean(document.body?.innerText.includes({}))",
                json!(text)
            )
        } else {
            let sel = json!(selector);
            match selector_state.unwrap_or(SelectorState::Attached) {
                SelectorState::Attached => format!("Boolean(document.querySelector({sel}))"),
                SelectorState::Detached => format!("!document.querySelector({sel})"),
                SelectorState::Visible => format!(
                    "(() => {{ const el = document.querySelector({sel}); if (!el) return false; const st = getComputedStyle(el); const r = el.getBoundingClientRect(); return st.display !== 'none' && st.visibility !== 'hidden' && parseFloat(st.opacity) > 0 && r.width > 0 && r.height > 0; }})()"
                ),
                SelectorState::Hidden => format!(
                    "(() => {{ const el = document.querySelector({sel}); if (!el) return true; const st = getComputedStyle(el); const r = el.getBoundingClientRect(); return st.display === 'none' || st.visibility === 'hidden' || parseFloat(st.opacity) === 0 || r.width === 0 || r.height === 0; }})()"
                ),
            }
        };
        let check = async {
            let doc = self.document().await?;
            loop {
                if self.is_kill_switch_tripped() {
                    return Err("全局急停已激活，已中止等待".to_owned());
                }
                self.require_document(&doc).await?;
                let Some(id) = self.isolated_world_context_id("pigcode-wait").await else {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                };
                let params = json!({"expression":expression,"contextId":id,"returnByValue":true});
                let res = self
                    .cdp
                    .call("Runtime.evaluate", params)
                    .await
                    .map_err(|e| e.to_string())?;
                if res.get("exceptionDetails").is_some() {
                    return Err("等待条件无效，请检查选择器".into());
                }
                if res["result"]["value"] == true {
                    self.require_document(&doc).await?;
                    return Ok("等待条件已满足".into());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        };
        tokio::time::timeout_at(until, check)
            .await
            .map_err(|_| "等待页面条件超时".to_owned())?
    }

    pub(super) async fn wait_for_navigation_expect(
        &self,
        url_pattern: Option<&str>,
        timeout: u64,
    ) -> Result<String, String> {
        const MAX_MS: u64 = 30_000;
        let ms = timeout.clamp(100, MAX_MS);
        let initial_rev = self.cdp.navigation_revision();
        let initial_doc = self.document().await?;
        let until = Instant::now() + Duration::from_millis(ms);
        let check = async {
            loop {
                if self.is_kill_switch_tripped() {
                    return Err("全局急停已激活，已中止等待导航".to_owned());
                }
                let doc = self.document().await?;
                let navigated = self.cdp.navigation_revision() != initial_rev
                    || doc.loader_id != initial_doc.loader_id
                    || doc.url != initial_doc.url;
                let url_ok = url_pattern.is_none_or(|p| url_matches_pattern(&doc.url, p));
                if navigated && url_ok {
                    *self.last_snapshot.lock().await = None;
                    return Ok(format!("页面已导航至 {}", doc.url));
                }
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        };
        tokio::time::timeout_at(until, check)
            .await
            .map_err(|_| "等待页面导航完成超时".to_owned())?
    }

    pub(super) async fn respond_to_dialog(
        &self,
        accept: bool,
        text: Option<&str>,
    ) -> Result<String, String> {
        let dialog = self
            .cdp
            .dialog()
            .ok_or("此标签页当前没有可处理的 JavaScript 对话框")?;
        if text.is_some_and(|s| s.chars().count() > 4096) {
            return Err("提示框回复超过 4096 个字符".into());
        }
        if let Some(origin) = &self.local_chrome_origin {
            Self::require_chrome_origin(origin, &dialog.url)?;
        }
        self.enforce_document_site_policy(&dialog.url)?;
        if text.is_some() && (!accept || dialog.kind != "prompt") {
            return Err("只有确认 prompt 对话框时可以提供 prompt_text".into());
        }
        let mut params = json!({"accept":accept});
        if let Some(id) = dialog.id {
            params["pigcodeDialogId"] = json!(id);
        }
        if let Some(text) = text {
            params["promptText"] = json!(text);
        }
        self.cdp
            .call("Page.handleJavaScriptDialog", params)
            .await
            .map_err(|e| e.to_string())?;
        self.cdp.confirm_dialog_reply(dialog.sequence).await?;
        if !self.cdp.dialog_open() {
            drop(
                self.cdp
                    .call(
                        "Runtime.releaseObjectGroup",
                        json!({"objectGroup":"pigcode-interactions"}),
                    )
                    .await,
            );
        }
        Ok(if accept {
            "已确认对话框"
        } else {
            "已取消对话框"
        }
        .into())
    }

    pub(super) async fn sensitive_action(
        &self,
        action: &BrowserAction,
        req: &BrowserBatchRequest,
    ) -> Result<Option<&'static str>, String> {
        let entering = matches!(
            action,
            BrowserAction::Type { .. }
                | BrowserAction::Fill { .. }
                | BrowserAction::PressKey { .. }
        );
        let activating = match action {
            BrowserAction::Click { .. }
            | BrowserAction::DoubleClick { .. }
            | BrowserAction::TripleClick { .. }
            | BrowserAction::Drag { .. } => true,
            BrowserAction::PressKey { key, modifiers } => matches!(
                super::KeyStroke::parse(key, modifiers)?.key.as_str(),
                "Enter" | " "
            ),
            BrowserAction::Type { press_enter, .. } => *press_enter,
            _ => false,
        };
        if let BrowserAction::Dialog { accept: true, .. } = action {
            return Ok(self
                .cdp
                .dialog()
                .and_then(|d| sensitive_reason(&d.message, &d.url, true, true, false, false)));
        }
        if !entering && !activating && !matches!(action, BrowserAction::Select { .. }) {
            return Ok(None);
        }
        let reference = match action {
            BrowserAction::Click { ref_id, .. } | BrowserAction::TripleClick { ref_id, .. } => {
                ref_id.as_deref()
            }
            BrowserAction::Type { ref_id, .. } => {
                ref_id.as_deref().filter(|s| !s.trim().is_empty())
            }
            BrowserAction::DoubleClick { ref_id, .. }
            | BrowserAction::Fill { ref_id, .. }
            | BrowserAction::Select { ref_id, .. } => Some(ref_id.as_str()),
            _ => None,
        };
        let (info, doc, observed, frame_is_loopback) = if let Some(r) = reference {
            let target = self.resolve_ref(r, req).await?;
            if target.source != crate::BrowserNodeSource::Ax
                && matches!(
                    action,
                    BrowserAction::Type { .. }
                        | BrowserAction::Fill { .. }
                        | BrowserAction::Select { .. }
                )
            {
                return Err("该引用用于指针操作，请选择可编辑的表单控件".into());
            }
            let id = target.checkbox.unwrap_or(target.id);
            let doc = target.document;
            let frame_is_loopback = match target.frame_id.as_deref() {
                Some(fid) if fid != doc.frame_id => {
                    // Fail closed if a child iframe's URL cannot be verified as loopback.
                    self.frame_url_by_id(fid)
                        .await
                        .as_deref()
                        .is_some_and(is_loopback_url)
                }
                _ => true,
            };
            let (name, password) = self
                .last_snapshot
                .lock()
                .await
                .as_ref()
                .and_then(|s| s.snapshot.nodes.iter().find(|n| n.ref_id == r))
                .map(|n| (n.name.clone().unwrap_or_default(), n.is_password))
                .unwrap_or_default();
            if password {
                return Ok(Some("检测到密码控件"));
            }
            let data = self
                .node_call(
                    id,
                    &doc,
                    target.frame_id.as_deref(),
                    CONTROL_INFO,
                    json!([{"value":target.source==crate::BrowserNodeSource::Dom}]),
                    false,
                )
                .await?
                .unwrap_or(Value::Null);
            (data, doc, name, frame_is_loopback)
        } else {
            let doc = self.document().await?;
            let point = match action {
                BrowserAction::Click {
                    coordinate: Some([x, y]),
                    ..
                }
                | BrowserAction::TripleClick {
                    coordinate: Some([x, y]),
                    ..
                }
                | BrowserAction::Drag { start: [x, y], .. }
                    if x.is_finite() && y.is_finite() =>
                {
                    json!([x, y])
                }
                BrowserAction::Type { ref_id: None, .. } | BrowserAction::PressKey { .. } => {
                    Value::Null
                }
                BrowserAction::Type {
                    ref_id: Some(r), ..
                } if r.trim().is_empty() => Value::Null,
                _ => return Err("无效的浏览器输入目标".into()),
            };
            let val = self.inspect_point_control_info(&doc, point).await?;
            (val, doc, String::new(), true)
        };
        if !info.is_object() || info["unavailable"] == true {
            return Err("无法核实输入目标的控件状态，请改用当前快照中的引用或人工接管".into());
        }
        let label = format!(
            "{} {}",
            observed,
            info["label"].as_str().unwrap_or_default()
        );
        let page = format!("{} {}", doc.url, self.current_title.lock().await.as_str());
        let both_loopback = is_loopback_url(&doc.url) && frame_is_loopback;
        Ok(sensitive_reason(
            &label,
            &page,
            entering,
            activating,
            info["password"] == true || info["otp"] == true,
            both_loopback,
        ))
    }

    pub(super) async fn inspect_point_control_info(
        &self,
        doc: &DocumentVersion,
        point: Value,
    ) -> Result<Value, String> {
        let inspect = r#"function(point,info) {
            let root=document, x=point?.[0], y=point?.[1], previous=null;
            for(let depth=0;depth<16;depth++) {
                const el=point?root.elementFromPoint(x,y):root.activeElement;
                if(!el||el===previous) return previous?info.call(previous):{unavailable:true};
                previous=el;
                if(el.localName==='iframe'||el.localName==='frame'){
                    if(!el.contentDocument) return {unavailable:true};
                    const box=el.getBoundingClientRect();x-=box.left+el.clientLeft;y-=box.top+el.clientTop;root=el.contentDocument;
                }else if(el.shadowRoot){root=el.shadowRoot;}else{return info.call(el);}
            }
            return {unavailable:true};
        }"#;
        let expr = format!("({inspect})({point}, {CONTROL_INFO})");
        let ctx_id = self
            .isolated_world_context_id("pigcode-control-info")
            .await
            .ok_or_else(|| "无法创建控件安全检查隔离上下文，拒绝在页面主世界执行".to_owned())?;
        let data = self
            .cdp
            .call(
                "Runtime.evaluate",
                json!({"expression":expr,"contextId":ctx_id,"returnByValue":true}),
            )
            .await
            .map_err(|e| e.to_string())?;
        if data.get("exceptionDetails").is_some() {
            return Err("无法读取目标控件状态，请重新观察".into());
        }
        self.require_document(doc).await?;
        Ok(data["result"]["value"].clone())
    }

    pub(super) async fn verify_force_click_topmost_safe(
        &self,
        doc: &DocumentVersion,
        point: (f64, f64),
    ) -> Result<(), String> {
        let info = self
            .inspect_point_control_info(doc, json!([point.0, point.1]))
            .await?;
        if !info.is_object() || info["unavailable"] == true {
            return Err("强制点击目标被跨源 iframe 或不可核实控件覆盖，拒绝投递鼠标事件".into());
        }
        let label = info["label"].as_str().unwrap_or_default();
        let page = format!("{} {}", doc.url, self.current_title.lock().await.as_str());
        if let Some(reason) = sensitive_reason(
            label,
            &page,
            false,
            true,
            info["password"] == true || info["otp"] == true,
            false,
        ) {
            return Err(format!(
                "强制点击位置顶层元素受保护（{reason}），已拒绝投递"
            ));
        }
        Ok(())
    }
}

fn is_loopback_url(raw: &str) -> bool {
    url::Url::parse(raw.trim())
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
        .is_some_and(|host| {
            host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "::1"
                || host == "[::1]"
        })
}

fn sensitive_reason(
    label: &str,
    page: &str,
    entering: bool,
    activating: bool,
    credential: bool,
    relax_page_captcha_heuristic: bool,
) -> Option<&'static str> {
    if credential {
        return Some("此处需要输入身份凭据");
    }
    let label = label.to_lowercase();
    let page = page.to_lowercase();
    let captcha_hit = if relax_page_captcha_heuristic {
        [
            "turnstile",
            "verify you are human",
            "人机验证",
            "滑动验证",
            "图形验证码",
            "captcha",
        ]
        .iter()
        .any(|s| label.contains(s))
    } else {
        [
            "turnstile",
            "verify you are human",
            "人机验证",
            "滑动验证",
            "图形验证码",
        ]
        .iter()
        .any(|s| page.contains(s) || label.contains(s))
            || label.contains("captcha")
            || page.contains("recaptcha")
            || page.contains("hcaptcha")
    };
    if captcha_hit {
        Some("此处需要人工验证")
    } else if entering
        && ([
            "one-time code",
            "verification code",
            "two-factor",
            "one-time password",
            "authenticator",
            "password",
            "密码",
            "验证码",
            "动态口令",
            "两步验证",
        ]
        .iter()
        .any(|s| label.contains(s))
            || label
                .split(|c: char| !c.is_alphanumeric())
                .any(|word| matches!(word, "otp" | "2fa")))
    {
        Some("此处需要输入身份凭据")
    } else if activating
        && [
            "pay now",
            "place order",
            "confirm payment",
            "buy now",
            "checkout",
            "立即支付",
            "确认付款",
            "提交订单",
        ]
        .iter()
        .any(|s| label.contains(s))
    {
        Some("此处可能提交付款或订单")
    } else {
        None
    }
}

fn url_matches_pattern(url: &str, pattern: &str) -> bool {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return true;
    }
    if !trimmed.contains('*') {
        return url.contains(trimmed);
    }
    let mut parts = trimmed.split('*').peekable();
    let starts_wildcard = trimmed.starts_with('*');
    let ends_wildcard = trimmed.ends_with('*');
    let mut rest = url;
    let mut first = true;
    while let Some(part) = parts.next() {
        let is_last = parts.peek().is_none();
        if part.is_empty() {
            first = false;
            continue;
        }
        if first && !starts_wildcard {
            let Some(after) = rest.strip_prefix(part) else {
                return false;
            };
            rest = after;
        } else if is_last && !ends_wildcard {
            return rest.ends_with(part);
        } else {
            let Some(pos) = rest.find(part) else {
                return false;
            };
            rest = &rest[pos + part.len()..];
        }
        first = false;
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn human_gates_match_credential_and_payment_operations() {
        assert!(sensitive_reason("Pay now", "", false, true, false, false).is_some());
        assert!(sensitive_reason("Read about payments", "", false, true, false, false).is_none());
        assert!(sensitive_reason("Pay now", "", false, false, false, false).is_none());
        assert!(sensitive_reason("", "", true, false, true, false).is_some());
        assert!(sensitive_reason("验证码", "", true, false, false, false).is_some());
        assert!(
            sensitive_reason(
                "Continue",
                "Verify you are human",
                false,
                true,
                false,
                false
            )
            .is_some()
        );
    }

    #[test]
    fn url_pattern_supports_substrings_and_wildcards() {
        assert!(url_matches_pattern(
            "https://example.com/app/orders/42?tab=1",
            "/orders/"
        ));
        assert!(url_matches_pattern(
            "https://example.com/app/orders/42?tab=1",
            "https://example.com/*/orders/*"
        ));
        assert!(!url_matches_pattern(
            "https://example.com/app/settings",
            "https://example.com/*/orders/*"
        ));
    }
}
