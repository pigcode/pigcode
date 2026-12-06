//! CEF 156 OSR handlers (`RenderHandler`, `DisplayHandler`, `LoadHandler`,
//! `DevToolsMessageObserver`, `Client`, and `App`) bridging Chromium directly to
//! Pigcode's `BrowserEvent` IPC stream.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use cef::rc::Rc as _;
use cef::{
    App, Browser, BrowserProcessHandler, BrowserSettings, CefString, Client, CommandLine,
    ContextMenuHandler, ContextMenuParams, CursorInfo, CursorType, DevToolsMessageObserver,
    DictionaryValue, DisplayHandler, Errorcode, Frame, ImplApp, ImplBrowser,
    ImplBrowserProcessHandler, ImplClient, ImplCommandLine, ImplContextMenuHandler,
    ImplDevToolsMessageObserver, ImplDisplayHandler, ImplFrame, ImplLifeSpanHandler,
    ImplLoadHandler, ImplMenuModel, ImplRenderHandler, LifeSpanHandler, LoadHandler, LogSeverity,
    MenuModel, PaintElementType, PopupFeatures, Range, Rect, RenderHandler, RunContextMenuCallback,
    ScreenInfo, WindowInfo, WindowOpenDisposition, WrapApp, WrapBrowserProcessHandler, WrapClient,
    WrapContextMenuHandler, WrapDevToolsMessageObserver, WrapDisplayHandler, WrapLifeSpanHandler,
    WrapLoadHandler, WrapRenderHandler, sys, wrap_app, wrap_browser_process_handler, wrap_client,
    wrap_context_menu_handler, wrap_dev_tools_message_observer, wrap_display_handler,
    wrap_life_span_handler, wrap_load_handler, wrap_render_handler,
};
use cef::{
    ImplRequestContextHandler, RequestContext, RequestContextHandler, WrapRequestContextHandler,
    wrap_request_context_handler,
};
use pigcode_browser_engine::{
    BrowserEvent, CdpEvent, DiagnosticsBuffer, DiagnosticsDelta, FrameDelivery, ImeCursorRect,
    PopupOverlayFrame, bgra_to_rgba_in_place, write_shm_frame,
};

#[cfg(target_os = "macos")]
type NativeCursor = *mut u8;
#[cfg(target_os = "linux")]
type NativeCursor = sys::cef_cursor_handle_t;
#[cfg(windows)]
type NativeCursor = sys::HCURSOR;

/// Shared event emitter broadcasting to all connected IPC clients (`pigcode-desktop` & `pigcode-host`).
pub type EventSink = Arc<dyn Fn(BrowserEvent) + Send + Sync>;

// Keep internal CDP IDs outside the range used by ordinary client calls.
pub const FIRST_DIAGNOSTIC_CDP_ID: i32 = 1 << 30;

wrap_request_context_handler! {
    pub struct RequestContextReady {
        ready: Arc<AtomicBool>,
    }

    impl RequestContextHandler {
        fn on_request_context_initialized(&self, _context: Option<&mut RequestContext>) {
            self.ready.store(true, Ordering::Release);
        }
    }
}

/// Shared mutable state for one CEF OSR tab.
#[derive(Debug)]
pub struct TabShared {
    pub tab_id: String,
    pub width_pt: f32,
    pub height_pt: f32,
    pub scale: f32,
    pub url: String,
    pub title: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub is_loading: bool,
    pub popup_visible: bool,
    pub popup_rect: [i32; 4],
    pub shm_key: String,
    pub popup_shm_key: String,
    pub frame_dir: PathBuf,
}

impl TabShared {
    pub fn emit_nav(&self, sink: &EventSink) {
        sink(BrowserEvent::NavigationStateChanged {
            tab_id: self.tab_id.clone(),
            url: self.url.clone(),
            title: self.title.clone(),
            can_go_back: self.can_go_back,
            can_go_forward: self.can_go_forward,
            is_loading: self.is_loading,
        });
    }
}

wrap_render_handler! {
    pub struct PigcodeRenderHandler {
        shared: Arc<Mutex<TabShared>>,
        frame_seq: Arc<AtomicU64>,
        awake: Arc<AtomicBool>,
        sink: EventSink,
    }

    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            let Some(rect) = rect else { return };
            let s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            rect.x = 0;
            rect.y = 0;
            rect.width = s.width_pt.round().max(320.0) as i32;
            rect.height = s.height_pt.round().max(200.0) as i32;
        }

        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            let s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            let r = Rect {
                x: 0,
                y: 0,
                width: s.width_pt.round().max(320.0) as i32,
                height: s.height_pt.round().max(200.0) as i32,
            };
            info.device_scale_factor = s.scale.clamp(1.0, 3.0);
            info.depth = 32;
            info.depth_per_component = 8;
            info.is_monochrome = 0;
            info.rect = r.clone();
            info.available_rect = r;
            1
        }

        fn on_popup_show(&self, _browser: Option<&mut Browser>, show: i32) {
            let visible = show != 0;
            let (tab_id, rect) = {
                let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
                s.popup_visible = visible;
                (s.tab_id.clone(), s.popup_rect)
            };
            if !visible {
                (self.sink)(BrowserEvent::PopupUpdated {
                    tab_id,
                    popup: PopupOverlayFrame {
                        visible: false,
                        rect,
                        pixel_width: 0,
                        pixel_height: 0,
                        shm_key: None,
                    },
                });
            }
        }

        fn on_popup_size(&self, _browser: Option<&mut Browser>, rect: Option<&Rect>) {
            let Some(r) = rect else { return };
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.popup_rect = [r.x, r.y, r.width, r.height];
        }

        fn on_ime_composition_range_changed(
            &self,
            _browser: Option<&mut Browser>,
            _selected_range: Option<&Range>,
            character_bounds: Option<&[Rect]>,
        ) {
            let Some(bounds) = character_bounds else { return };
            let Some(last) = bounds.last() else { return };
            let tab_id = self
                .shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tab_id
                .clone();
            (self.sink)(BrowserEvent::ImeCursorRectChanged {
                tab_id,
                rect: ImeCursorRect {
                    x: last.x,
                    y: last.y,
                    width: last.width.max(2) as u32,
                    height: last.height.max(18) as u32,
                },
            });
        }

        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            type_: PaintElementType,
            dirty_rects: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if !self.awake.load(Ordering::Acquire) || buffer.is_null() || width <= 0 || height <= 0 {
                return;
            }
            let w = width as u32;
            let h = height as u32;
            let len = (w as usize) * (h as usize) * 4;
            // SAFETY: CEF guarantees `buffer` points to `width * height * 4` BGRA bytes for this callback.
            let mut rgba = unsafe { std::slice::from_raw_parts(buffer, len) }.to_vec();
            bgra_to_rgba_in_place(&mut rgba);

            let is_view = type_ == PaintElementType::default();
            let (tab_id, frame_dir, shm_key, popup_shm_key, popup_rect) = {
                let s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
                (
                    s.tab_id.clone(),
                    s.frame_dir.clone(),
                    s.shm_key.clone(),
                    s.popup_shm_key.clone(),
                    s.popup_rect,
                )
            };

            if is_view {
                if write_shm_frame(&frame_dir, &shm_key, &rgba).is_err() {
                    return;
                }
                let rects: Vec<[u32; 4]> = dirty_rects
                    .map(|rs| {
                        rs.iter()
                            .filter(|r| r.width > 0 && r.height > 0)
                            .map(|r| {
                                [
                                    r.x.max(0) as u32,
                                    r.y.max(0) as u32,
                                    r.width as u32,
                                    r.height as u32,
                                ]
                            })
                            .collect()
                    })
                    .filter(|v: &Vec<[u32; 4]>| !v.is_empty())
                    .unwrap_or_else(|| vec![[0, 0, w, h]]);
                let frame_id = self.frame_seq.fetch_add(1, Ordering::Relaxed) + 1;
                (self.sink)(BrowserEvent::FrameReady {
                    tab_id,
                    frame: FrameDelivery::SoftwareDirtyRects {
                        frame_id,
                        width: w,
                        height: h,
                        dirty_rects: rects,
                        shm_key,
                    },
                });
            } else if write_shm_frame(&frame_dir, &popup_shm_key, &rgba).is_ok() {
                (self.sink)(BrowserEvent::PopupUpdated {
                    tab_id,
                    popup: PopupOverlayFrame {
                        visible: true,
                        rect: [
                            popup_rect[0],
                            popup_rect[1],
                            if popup_rect[2] > 0 {
                                popup_rect[2]
                            } else {
                                width
                            },
                            if popup_rect[3] > 0 {
                                popup_rect[3]
                            } else {
                                height
                            },
                        ],
                        pixel_width: w,
                        pixel_height: h,
                        shm_key: Some(popup_shm_key),
                    },
                });
            }
        }
    }
}

wrap_display_handler! {
    pub struct PigcodeDisplayHandler {
        shared: Arc<Mutex<TabShared>>,
        diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
        sink: EventSink,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if let Some(f) = frame.as_deref()
                && f.is_main() != 1
            {
                return;
            }
            let Some(u) = url else { return };
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.url = u.to_string();
            s.emit_nav(&self.sink);
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            let Some(t) = title else { return };
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.title = t.to_string();
            s.emit_nav(&self.sink);
        }

        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: NativeCursor,
            type_: CursorType,
            _custom: Option<&CursorInfo>,
        ) -> i32 {
            use sys::cef_cursor_type_t as C;
            let cursor_name = match *type_.as_ref() {
                C::CT_HAND => "pointer",
                C::CT_IBEAM | C::CT_VERTICALTEXT => "text",
                C::CT_GRAB => "grab",
                C::CT_GRABBING => "grabbing",
                _ => "default",
            };
            let tab_id = self
                .shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tab_id
                .clone();
            (self.sink)(BrowserEvent::CursorChanged {
                tab_id,
                cursor_name: cursor_name.to_owned(),
            });
            1
        }

        fn on_console_message(
            &self,
            _browser: Option<&mut Browser>,
            level: LogSeverity,
            message: Option<&CefString>,
            source: Option<&CefString>,
            line: i32,
        ) -> i32 {
            let sev = *level.as_ref();
            if sev == sys::cef_log_severity_t::LOGSEVERITY_ERROR
                || sev == sys::cef_log_severity_t::LOGSEVERITY_FATAL
                || sev == sys::cef_log_severity_t::LOGSEVERITY_WARNING
            {
                let tab_id = self
                    .shared
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .tab_id
                    .clone();
                let lvl = if sev == sys::cef_log_severity_t::LOGSEVERITY_WARNING {
                    "warning"
                } else {
                    "error"
                };
                let diagnostic = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner())
                    .push_console(
                        lvl,
                        message.map(|m| m.to_string()).unwrap_or_default(),
                        source.map(|u| u.to_string()).filter(|s| !s.is_empty()),
                        u32::try_from(line).ok(),
                    );
                (self.sink)(BrowserEvent::DiagnosticsUpdated {
                    tab_id,
                    delta: DiagnosticsDelta {
                        console_errors: vec![diagnostic],
                        network_failures: Vec::new(),
                    },
                    request_id: None,
                });
            }
            0
        }
    }
}

wrap_load_handler! {
    pub struct PigcodeLoadHandler {
        shared: Arc<Mutex<TabShared>>,
        diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
        sink: EventSink,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: i32,
            can_go_back: i32,
            can_go_forward: i32,
        ) {
            let mut s = self.shared.lock().unwrap_or_else(|p| p.into_inner());
            s.is_loading = is_loading != 0;
            s.can_go_back = can_go_back != 0;
            s.can_go_forward = can_go_forward != 0;
            s.emit_nav(&self.sink);
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if let Some(f) = frame.as_deref()
                && f.is_main() != 1
            {
                return;
            }
            // Ignore benign ERR_ABORTED (-3) triggered by rapid re-navigation or redirect.
            if *error_code.as_ref() == sys::cef_errorcode_t::ERR_ABORTED {
                return;
            }
            let tab_id = self
                .shared
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .tab_id
                .clone();
            let url = failed_url.map(|u| u.to_string()).unwrap_or_default();
            let reason = error_text
                .map(|e| e.to_string())
                .unwrap_or_else(|| "ERR_LOAD_FAILED".to_owned());
            let diagnostic = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner())
                .push_network(url, None, reason);
            (self.sink)(BrowserEvent::DiagnosticsUpdated {
                tab_id,
                delta: DiagnosticsDelta {
                    console_errors: Vec::new(),
                    network_failures: vec![diagnostic],
                },
                request_id: None,
            });
        }
    }
}

wrap_life_span_handler! {
    pub struct PigcodeLifeSpanHandler {
        shared: Arc<Mutex<TabShared>>,
    }

    impl LifeSpanHandler {
        /// Intercepts `target="_blank"` and `window.open(...)` links (such as Baidu search results
        /// or external doc links) so they load cleanly in the current Pigcode Browser tab instead
        /// of spawning an unattached native Chromium popup window.
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            _target_disposition: WindowOpenDisposition,
            _user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            _window_info: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra_info: Option<&mut Option<DictionaryValue>>,
            _no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            if let Some(url) = target_url.map(|u| u.to_string())
                && (url.starts_with("http://") || url.starts_with("https://"))
                && let Some(b) = browser
                && let Some(main) = b.main_frame()
            {
                if let Ok(mut s) = self.shared.lock() {
                    s.url = url.clone();
                }
                main.load_url(Some(&CefString::from(url.as_str())));
            }
            1
        }
    }
}

wrap_context_menu_handler! {
    pub struct PigcodeContextMenuHandler;

    impl ContextMenuHandler {
        fn on_before_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
        ) {
            if let Some(m) = model {
                m.clear();
            }
        }

        fn run_context_menu(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>,
            _model: Option<&mut MenuModel>,
            _callback: Option<&mut RunContextMenuCallback>,
        ) -> ::std::os::raw::c_int {
            1
        }
    }
}

wrap_dev_tools_message_observer! {
    pub struct PigcodeCdpObserver {
        tab_id: String,
        diagnostics: Arc<Mutex<DiagnosticsBuffer>>,
        sink: EventSink,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: i32,
            success: i32,
            result: Option<&[u8]>,
        ) {
            if (FIRST_DIAGNOSTIC_CDP_ID..=FIRST_DIAGNOSTIC_CDP_ID + 1).contains(&message_id) {
                return;
            }
            let parsed = result
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                .unwrap_or_else(|| serde_json::json!({}));
            (self.sink)(BrowserEvent::CdpResult {
                tab_id: self.tab_id.clone(),
                call_id: message_id,
                ok: success != 0,
                result: parsed,
            });
        }

        fn on_dev_tools_event(
            &self,
            _browser: Option<&mut Browser>,
            method: Option<&CefString>,
            params: Option<&[u8]>,
        ) {
            let Some(m) = method else { return };
            let method_str = m.to_string();
            if matches!(method_str.as_str(),"Page.javascriptDialogOpening"|"Page.javascriptDialogClosed"){return;}
            let parsed = params
                .and_then(|b| serde_json::from_slice::<serde_json::Value>(b).ok())
                .unwrap_or_else(|| serde_json::json!({}));

            // Console messages also arrive through the display handler with source and line
            // information. Only ingest CDP's network events into the sidecar ring.
            if matches!(
                method_str.as_str(),
                "Network.responseReceived" | "Network.loadingFailed"
            ) {
                let delta = {
                    let mut buf = self.diagnostics.lock().unwrap_or_else(|p| p.into_inner());
                    let previous = buf.sequence();
                    buf.ingest_cdp_event(&CdpEvent {
                        method: method_str.clone(),
                        params: parsed.clone(),
                    });
                    buf.delta_since(previous)
                };
                if !delta.is_empty() {
                    (self.sink)(BrowserEvent::DiagnosticsUpdated {
                        tab_id: self.tab_id.clone(),
                        delta,
                        request_id: None,
                    });
                }
            }

            (self.sink)(BrowserEvent::CdpEvent {
                tab_id: self.tab_id.clone(),
                method: method_str,
                params: parsed,
            });
        }
    }
}

wrap_client! {
    pub struct PigcodeTabClient {
        render: RenderHandler,
        display: DisplayHandler,
        load: LoadHandler,
        life_span: LifeSpanHandler,
        context_menu: ContextMenuHandler,
        dialog:cef::JsdialogHandler,
    }

    impl Client {
        fn jsdialog_handler(&self) -> Option<cef::JsdialogHandler> {
            Some(self.dialog.clone())
        }
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.display.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.load.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.context_menu.clone())
        }
    }
}

wrap_browser_process_handler! {
    pub struct PigcodeBrowserProcessHandler {
        pump_tx: mpsc::Sender<i64>,
    }

    impl BrowserProcessHandler {
        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            let _ = self.pump_tx.send(delay_ms);
        }
    }
}

wrap_app! {
    pub struct PigcodeCefApp {
        headless: bool,
        browser_process_handler: BrowserProcessHandler,
    }

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(self.browser_process_handler.clone())
        }

        fn on_before_command_line_processing(
            &self,
            _process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            let Some(cmd) = command_line else { return };
            cmd.append_switch(Some(&CefString::from("disable-background-timer-throttling")));
            cmd.append_switch(Some(&CefString::from("disable-renderer-backgrounding")));
            // Keep macOS dev/ad-hoc runs from blocking on Keychain unlock prompts.
            #[cfg(target_os = "macos")]
            cmd.append_switch(Some(&CefString::from("use-mock-keychain")));
            if self.headless {
                #[cfg(target_os = "linux")]
                cmd.append_switch_with_value(
                    Some(&CefString::from("ozone-platform")),
                    Some(&CefString::from("headless")),
                );
                cmd.append_switch(Some(&CefString::from("disable-gpu")));
            }
        }
    }
}
