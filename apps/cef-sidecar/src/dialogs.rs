//! Windowless CEF has no native parent for JavaScript modals. Keep Chromium's
//! continuation on its UI thread until the workbench or authorized CDP session replies.
use crate::handlers::EventSink;
use cef::rc::Rc as _;
use cef::{
    Browser, CefString, ImplBrowser, ImplFrame, ImplJsdialogCallback, ImplJsdialogHandler,
    JsdialogCallback, JsdialogHandler, JsdialogType, WrapJsdialogHandler, sys,
    wrap_jsdialog_handler,
};
use pigcode_browser_engine::{BrowserEvent, ipc::BrowserDialog};
use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
};

#[derive(Clone)]
pub struct DialogSlot {
    tab: String,
    sink: EventSink,
    active_clients: Arc<AtomicUsize>,
    pending: Rc<RefCell<Option<(BrowserDialog, JsdialogCallback)>>>,
}

impl DialogSlot {
    pub fn new(tab: String, sink: EventSink, active_clients: Arc<AtomicUsize>) -> Self {
        Self {
            tab,
            sink,
            active_clients,
            pending: Rc::default(),
        }
    }
    fn show(
        &self,
        kind: &str,
        url: String,
        message: Option<&CefString>,
        default: Option<&CefString>,
        cb: Option<&mut JsdialogCallback>,
    ) -> i32 {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let Some(callback) = cb else { return 0 };
        if self.active_clients.load(Ordering::Acquire) == 0 {
            let empty = CefString::from("");
            callback.cont(0, Some(&empty));
            return 1;
        }
        let state = BrowserDialog {
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            kind: kind.into(),
            url,
            message: message
                .map(ToString::to_string)
                .unwrap_or_default()
                .chars()
                .take(2048)
                .collect(),
            default_prompt: default
                .map(ToString::to_string)
                .unwrap_or_default()
                .chars()
                .take(4096)
                .collect(),
        };
        if let Some((_, old_cb)) = self
            .pending
            .borrow_mut()
            .replace((state.clone(), callback.clone()))
        {
            let empty = CefString::from("");
            old_cb.cont(0, Some(&empty));
        }
        self.publish(Some(state));
        1
    }
    fn publish(&self, dialog: Option<BrowserDialog>) {
        let (method, params) = match dialog.as_ref() {
            Some(d) => (
                "Page.javascriptDialogOpening",
                serde_json::json!({"type":d.kind,"url":d.url,"message":d.message,"defaultPrompt":d.default_prompt,"hasBrowserHandler":true,"pigcodeDialogId":d.id}),
            ),
            None => ("Page.javascriptDialogClosed", serde_json::json!({})),
        };
        (self.sink)(BrowserEvent::JavascriptDialog {
            tab_id: self.tab.clone(),
            dialog,
        });
        (self.sink)(BrowserEvent::CdpEvent {
            tab_id: self.tab.clone(),
            method: method.into(),
            params,
        });
    }
    pub fn replay(&self) {
        if let Some((state, _)) = self.pending.borrow().as_ref() {
            self.publish(Some(state.clone()));
        }
    }
    pub fn reset(&self) {
        if let Some((_, old_cb)) = self.pending.borrow_mut().take() {
            let empty = CefString::from("");
            old_cb.cont(0, Some(&empty));
            self.publish(None);
        }
    }
    pub fn reply(
        &self,
        id: Option<u64>,
        accept: bool,
        input: Option<&str>,
    ) -> Result<(), &'static str> {
        let mut slot = self.pending.borrow_mut();
        let (state, _) = slot.as_ref().ok_or("该对话框已关闭")?;
        if id.is_some_and(|id| id != state.id) {
            return Err("对话框已变化，请重新观察");
        }
        if input.is_some() && (!accept || state.kind != "prompt") {
            return Err("此决定不接受提示框文本");
        }
        let (state, callback) = slot.take().unwrap();
        drop(slot);
        self.publish(None);
        let text = CefString::from(input.unwrap_or(&state.default_prompt));
        callback.cont(i32::from(accept), Some(&text));
        Ok(())
    }
}

wrap_jsdialog_handler! {
    pub struct DialogHandler {
        slot: DialogSlot,
    }
    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin: Option<&CefString>,
            kind: JsdialogType,
            message: Option<&CefString>,
            default: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress: Option<&mut i32>,
        ) -> i32 {
            let kind = match kind.as_ref() {
                sys::cef_jsdialog_type_t::JSDIALOGTYPE_ALERT => "alert",
                sys::cef_jsdialog_type_t::JSDIALOGTYPE_CONFIRM => "confirm",
                sys::cef_jsdialog_type_t::JSDIALOGTYPE_PROMPT => "prompt",
                _ => return 0,
            };
            let url = origin.map(ToString::to_string).unwrap_or_default();
            self.slot.show(kind, url, message, default, callback)
        }

        fn on_before_unload_dialog(
            &self,
            browser: Option<&mut Browser>,
            message: Option<&CefString>,
            _reload: i32,
            callback: Option<&mut JsdialogCallback>,
        ) -> i32 {
            let url = browser.and_then(|browser| browser.main_frame())
                .map(|frame| CefString::from(&frame.url()).to_string()).unwrap_or_default();
            self.slot.show("beforeunload", url, message, None, callback)
        }

        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            self.slot.reset();
        }
    }
}
