//! CEF 156 OSR handlers (`RenderHandler`, `DisplayHandler`, `LoadHandler`,
//! `DevToolsMessageObserver`, `Client`, and `App`) bridging Chromium directly to
//! Pigcode's `BrowserEvent` IPC stream.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use cef::rc::Rc as _;
use cef::{
    App, BeforeDownloadCallback, Browser, BrowserProcessHandler, BrowserSettings, CefString,
    CefStringList, Client, CommandLine, ContextMenuHandler, ContextMenuParams, CursorInfo,
    CursorType, DevToolsMessageObserver, DialogHandler, DictionaryValue, DisplayHandler,
    DownloadHandler, DownloadItem, DownloadItemCallback, Errorcode, FileDialogCallback,
    FileDialogMode, Frame, ImplApp, ImplBeforeDownloadCallback, ImplBrowser,
    ImplBrowserProcessHandler, ImplClient, ImplCommandLine, ImplContextMenuHandler,
    ImplDevToolsMessageObserver, ImplDialogHandler, ImplDisplayHandler, ImplDownloadHandler,
    ImplDownloadItem, ImplFileDialogCallback, ImplFrame, ImplLifeSpanHandler, ImplLoadHandler,
    ImplMediaAccessCallback, ImplMenuModel, ImplPermissionHandler, ImplPermissionPromptCallback,
    ImplRenderHandler, ImplRequest, ImplRequestHandler, LifeSpanHandler, LoadHandler, LogSeverity,
    MediaAccessCallback, MenuModel, PaintElementType, PermissionHandler, PermissionPromptCallback,
    PermissionRequestResult, PopupFeatures, Range, Rect, RenderHandler, Request, RequestHandler,
    RunContextMenuCallback, ScreenInfo, WindowInfo, WindowOpenDisposition, WrapApp,
    WrapBrowserProcessHandler, WrapClient, WrapContextMenuHandler, WrapDevToolsMessageObserver,
    WrapDialogHandler, WrapDisplayHandler, WrapDownloadHandler, WrapLifeSpanHandler,
    WrapLoadHandler, WrapPermissionHandler, WrapRenderHandler, WrapRequestHandler, sys, wrap_app,
    wrap_browser_process_handler, wrap_client, wrap_context_menu_handler,
    wrap_dev_tools_message_observer, wrap_dialog_handler, wrap_display_handler,
    wrap_download_handler, wrap_life_span_handler, wrap_load_handler, wrap_permission_handler,
    wrap_render_handler, wrap_request_handler,
};
use cef::{
    ImplRequestContextHandler, RequestContext, RequestContextHandler, WrapRequestContextHandler,
    wrap_request_context_handler,
};
use pigcode_browser_engine::{
    BrowserEvent, BrowserSitePermissionsStore, CdpEvent, DiagnosticsBuffer, DiagnosticsDelta,
    DownloadEntry, FrameDelivery, ImeCursorRect, PopupOverlayFrame, SiteAccessDecision,
    SitePermissionDecision, SitePermissionKind, SitePolicy, bgra_to_rgba_in_place, write_shm_frame,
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
        profile_dir: PathBuf,
        open_browsers: Arc<AtomicUsize>,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, _browser: Option<&mut Browser>) {
            self.open_browsers.fetch_add(1, Ordering::AcqRel);
        }

        fn on_before_close(&self, _browser: Option<&mut Browser>) {
            let mut current = self.open_browsers.load(Ordering::Acquire);
            while current > 0 {
                match self.open_browsers.compare_exchange_weak(
                    current,
                    current - 1,
                    Ordering::AcqRel,
                    Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => current = actual,
                }
            }
        }

        /// Intercepts `target="_blank"` and `window.open(...)` links (such as search results
        /// or external doc links) so they load cleanly in the current Pigcode Browser tab instead
        /// of spawning an unattached native Chromium popup window, subject to [`SitePolicy`].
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
                && matches!(
                    SitePolicy::load_from_profile(&self.profile_dir).evaluate_url(&url),
                    Ok(SiteAccessDecision::Allow)
                )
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

// Cancels native OS file-chooser modals in OSR mode so `<input type="file">` clicks
// never block headless or windowless sessions; file uploads go through explicit CDP.
wrap_dialog_handler! {
    pub struct PigcodeFileDialogHandler;

    impl DialogHandler {
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            _mode: FileDialogMode,
            _title: Option<&CefString>,
            _default_file_path: Option<&CefString>,
            _accept_filters: Option<&mut CefStringList>,
            _accept_extensions: Option<&mut CefStringList>,
            _accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> ::std::os::raw::c_int {
            if let Some(cb) = callback {
                cb.cancel();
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
            if (FIRST_DIAGNOSTIC_CDP_ID..=FIRST_DIAGNOSTIC_CDP_ID + 2).contains(&message_id) {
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

        fn on_dev_tools_agent_detached(&self, _browser: Option<&mut Browser>) {
            (self.sink)(BrowserEvent::CdpEvent {
                tab_id: self.tab_id.clone(),
                method: "Inspector.detached".to_owned(),
                params: serde_json::json!({ "reason": "cef_devtools_agent_detached" }),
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

            // Track request URLs (`requestWillBeSent`), HTTP/network failures, and Chromium `Log.entryAdded`.
            if matches!(
                method_str.as_str(),
                "Network.requestWillBeSent"
                    | "Network.responseReceived"
                    | "Network.loadingFailed"
                    | "Log.entryAdded"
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

wrap_download_handler! {
    pub struct PigcodeDownloadHandler {
        tab_id: String,
        download_dir: PathBuf,
        sink: EventSink,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let raw_name = suggested_name
                .map(|s| s.to_string())
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "download.bin".to_owned());
            let clean_name: String = std::path::Path::new(&raw_name)
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download.bin".to_owned())
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let id = download_item.as_ref().map(|item| item.id()).unwrap_or(0);
            let url = download_item
                .as_ref()
                .map(|item| CefString::from(&item.url()).to_string())
                .unwrap_or_default();
            if std::fs::create_dir_all(&self.download_dir).is_ok() {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = std::fs::set_permissions(
                        &self.download_dir,
                        std::fs::Permissions::from_mode(0o700),
                    );
                }
            }
            let target_path = self.download_dir.join(format!("{id}-{clean_name}"));
            let target_str = target_path.to_string_lossy().into_owned();
            if let Some(cb) = callback {
                cb.cont(Some(&CefString::from(target_str.as_str())), 0);
            }
            (self.sink)(BrowserEvent::DownloadUpdated {
                tab_id: self.tab_id.clone(),
                download: DownloadEntry {
                    guid: format!("cef-dl-{id}"),
                    url,
                    suggested_filename: clean_name,
                    state: "in_progress".to_owned(),
                    received_bytes: 0,
                    total_bytes: download_item
                        .as_ref()
                        .map(|item| item.total_bytes().max(0) as u64)
                        .unwrap_or(0),
                    saved_path: Some(target_str),
                },
            });
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            _callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else { return };
            if item.is_valid() == 0 {
                return;
            }
            let state = if item.is_complete() != 0 {
                "completed"
            } else if item.is_canceled() != 0 || item.is_interrupted() != 0 {
                "canceled"
            } else {
                "in_progress"
            };
            let full_path = CefString::from(&item.full_path()).to_string();
            let suggested = CefString::from(&item.suggested_file_name()).to_string();
            (self.sink)(BrowserEvent::DownloadUpdated {
                tab_id: self.tab_id.clone(),
                download: DownloadEntry {
                    guid: format!("cef-dl-{}", item.id()),
                    url: CefString::from(&item.url()).to_string(),
                    suggested_filename: if suggested.is_empty() {
                        std::path::Path::new(&full_path)
                            .file_name()
                            .map(|s| s.to_string_lossy().into_owned())
                            .unwrap_or_else(|| "download".to_owned())
                    } else {
                        suggested
                    },
                    state: state.to_owned(),
                    received_bytes: item.received_bytes().max(0) as u64,
                    total_bytes: item.total_bytes().max(0) as u64,
                    saved_path: (!full_path.is_empty()).then_some(full_path),
                },
            });
        }
    }
}

wrap_permission_handler! {
    pub struct PigcodePermissionHandler {
        profile_dir: PathBuf,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 1 };
            let origin = requesting_origin.map(|s| s.to_string()).unwrap_or_default();
            let store = BrowserSitePermissionsStore::load(&self.profile_dir);
            let mut granted = 0u32;
            let audio_bit = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_AUDIO_CAPTURE as u32;
            let video_bit = sys::cef_media_access_permission_types_t::CEF_MEDIA_PERMISSION_DEVICE_VIDEO_CAPTURE as u32;
            if (requested_permissions & audio_bit) != 0
                && store.evaluate(&origin, SitePermissionKind::Microphone) == SitePermissionDecision::Allow
            {
                granted |= audio_bit;
            }
            if (requested_permissions & video_bit) != 0
                && store.evaluate(&origin, SitePermissionKind::Camera) == SitePermissionDecision::Allow
            {
                granted |= video_bit;
            }
            if granted != 0 {
                cb.cont(granted);
            } else {
                cb.cancel();
            }
            1
        }

        fn on_show_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            _prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(cb) = callback else { return 1 };
            let origin = requesting_origin.map(|s| s.to_string()).unwrap_or_default();
            let store = BrowserSitePermissionsStore::load(&self.profile_dir);
            let mut kinds = Vec::new();
            let check = |bit: sys::cef_permission_request_types_t| (requested_permissions & (bit as u32)) != 0;
            if check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_STREAM)
                || check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CAMERA_PAN_TILT_ZOOM)
            {
                kinds.push(SitePermissionKind::Camera);
            }
            if check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_MIC_STREAM) {
                kinds.push(SitePermissionKind::Microphone);
            }
            if check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_GEOLOCATION) {
                kinds.push(SitePermissionKind::Geolocation);
            }
            if check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_NOTIFICATIONS) {
                kinds.push(SitePermissionKind::Notifications);
            }
            if check(sys::cef_permission_request_types_t::CEF_PERMISSION_TYPE_CLIPBOARD) {
                kinds.push(SitePermissionKind::Clipboard);
            }
            let allow = !kinds.is_empty()
                && kinds
                    .iter()
                    .all(|k| store.evaluate(&origin, *k) == SitePermissionDecision::Allow);
            let result = if allow {
                PermissionRequestResult::from(
                    sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_ACCEPT,
                )
            } else {
                PermissionRequestResult::from(
                    sys::cef_permission_request_result_t::CEF_PERMISSION_RESULT_DENY,
                )
            };
            cb.cont(result);
            1
        }
    }
}

wrap_request_handler! {
    pub struct PigcodeRequestHandler {
        tab_id: String,
        profile_dir: PathBuf,
        sink: EventSink,
    }

    impl RequestHandler {
        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let Some(req) = request else { return 0 };
            let url = CefString::from(&req.url()).to_string();
            if url.is_empty() || url.eq_ignore_ascii_case("about:blank") {
                return 0;
            }
            let is_main = frame.as_ref().is_none_or(|f| f.is_main() != 0);
            if !is_main && (url.starts_with("data:") || url.starts_with("blob:")) {
                return 0;
            }
            let policy = SitePolicy::load_from_profile(&self.profile_dir);
            if let Ok(SiteAccessDecision::Deny { reason }) = policy.evaluate_url(&url) {
                if is_main {
                    (self.sink)(BrowserEvent::Error {
                        tab_id: Some(self.tab_id.clone()),
                        message: reason,
                    });
                }
                return 1;
            }
            0
        }
    }
}

#[derive(Clone)]
pub struct TabHandlers {
    pub render: RenderHandler,
    pub display: DisplayHandler,
    pub load: LoadHandler,
    pub life_span: LifeSpanHandler,
    pub context_menu: ContextMenuHandler,
    pub dialog: cef::JsdialogHandler,
    pub file_dialog: DialogHandler,
    pub download: DownloadHandler,
    pub permission: PermissionHandler,
    pub request: RequestHandler,
}

wrap_client! {
    pub struct PigcodeTabClient {
        handlers: TabHandlers,
    }

    impl Client {
        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(self.handlers.file_dialog.clone())
        }
        fn jsdialog_handler(&self) -> Option<cef::JsdialogHandler> {
            Some(self.handlers.dialog.clone())
        }
        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(self.handlers.download.clone())
        }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(self.handlers.permission.clone())
        }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.handlers.request.clone())
        }
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.handlers.render.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.handlers.display.clone())
        }
        fn load_handler(&self) -> Option<LoadHandler> {
            Some(self.handlers.load.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.handlers.life_span.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.handlers.context_menu.clone())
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
        ignore_certificate_errors: bool,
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
            // Only bypass Keychain prompts in debug/explicitly opted-in test environments;
            // production builds must encrypt persistent cookies via the real macOS Keychain.
            #[cfg(target_os = "macos")]
            if cfg!(debug_assertions)
                || std::env::var_os("PIGCODE_CEF_MOCK_KEYCHAIN").as_deref()
                    == Some(std::ffi::OsStr::new("1"))
            {
                cmd.append_switch(Some(&CefString::from("use-mock-keychain")));
            }
            if self.headless {
                #[cfg(target_os = "linux")]
                cmd.append_switch_with_value(
                    Some(&CefString::from("ozone-platform")),
                    Some(&CefString::from("headless")),
                );
                cmd.append_switch(Some(&CefString::from("disable-gpu")));
            }
            if self.ignore_certificate_errors {
                cmd.append_switch(Some(&CefString::from("ignore-certificate-errors")));
            }
        }
    }
}
