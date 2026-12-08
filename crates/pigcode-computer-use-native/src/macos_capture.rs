//! ScreenCaptureKit capture with a window-server freshness check.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{NSObject, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send, sel};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetDataSize, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::{NSArray, NSDictionary, NSError, NSNumber, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCFrameStatus, SCShareableContent, SCStream, SCStreamConfiguration,
    SCStreamDelegate, SCStreamFrameInfoDisplayTime, SCStreamFrameInfoStatus, SCStreamOutput,
    SCStreamOutputType, SCWindow,
};
use pigcode_computer_use::{BackendError, LiveFrame, WindowStreamHandle};

const CATALOG_TIMEOUT: Duration = Duration::from_secs(3);
const FRAME_TIMEOUT: Duration = Duration::from_secs(2);
const LIVE_START_TIMEOUT: Duration = Duration::from_secs(3);
const LIVE_STOP_TIMEOUT: Duration = Duration::from_millis(750);
const DEFAULT_LIVE_WIDTH_PT: f64 = 1280.0;
const DEFAULT_LIVE_HEIGHT_PT: f64 = 720.0;
const MIN_LIVE_DIM: u32 = 128;
const MAX_LIVE_DIM: u32 = 1920;
const MIN_LIVE_FPS: u32 = 1;
const MAX_LIVE_FPS: u32 = 15;

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
}

#[derive(Clone, Copy)]
pub(super) enum CaptureTarget {
    Display(u32),
    Window { id: u32, pid: u32 },
}

pub(super) struct CapturedPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

struct Catalog(Retained<SCShareableContent>);

// SAFETY: ScreenCaptureKit returns an immutable catalog through an asynchronous callback.
// The capture worker takes sole ownership and only reads it when constructing a filter.
unsafe impl Send for Catalog {}

struct OutputState {
    after: u64,
    complete: AtomicBool,
    result: SyncSender<Result<CapturedPixels, BackendError>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. The callback state is thread-safe.
    #[unsafe(super(NSObject))]
    #[ivars = OutputState]
    struct PigcodeCaptureOutput;

    unsafe impl NSObjectProtocol for PigcodeCaptureOutput {}

    unsafe impl SCStreamOutput for PigcodeCaptureOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer_of_type(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    let state = self.ivars();
                    if output_type != SCStreamOutputType::Screen
                        || state.complete.load(Ordering::Acquire)
                        || !is_fresh_frame(sample, state.after)
                    {
                        return;
                    }
                    // SAFETY: the checked sample belongs to this ScreenCaptureKit screen callback.
                    let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                        return;
                    };
                    if !state.complete.swap(true, Ordering::AcqRel) {
                        drop(state.result.try_send(copy_pixels(&buffer)));
                    }
                });
            }));
            if result.is_err() {
                tracing::error!("macOS ScreenCaptureKit one-shot sample callback panicked");
                let state = self.ivars();
                if !state.complete.swap(true, Ordering::AcqRel) {
                    drop(
                        state
                            .result
                            .try_send(Err(capture_error("截图回调发生内部异常"))),
                    );
                }
            }
        }
    }
);

impl PigcodeCaptureOutput {
    fn new(state: OutputState) -> Retained<Self> {
        let allocated = Self::alloc().set_ivars(state);
        // SAFETY: NSObject's designated initializer needs no arguments.
        unsafe { msg_send![super(allocated), init] }
    }
}

struct LiveOutputState {
    stopped: Arc<AtomicBool>,
    on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
    external_stop: SyncSender<()>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements. All ivars are thread-safe (`Arc<AtomicBool>`,
    // `Send + Sync` callback, and `SyncSender<()>`).
    #[unsafe(super(NSObject))]
    #[ivars = LiveOutputState]
    struct PigcodeLiveStreamOutput;

    unsafe impl NSObjectProtocol for PigcodeLiveStreamOutput {}

    unsafe impl SCStreamOutput for PigcodeLiveStreamOutput {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn stream_did_output_sample_buffer_of_type(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            output_type: SCStreamOutputType,
        ) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    let state = self.ivars();
                    if output_type != SCStreamOutputType::Screen
                        || state.stopped.load(Ordering::Acquire)
                    {
                        return;
                    }
                    match sample_frame_status(sample) {
                        Some(SCFrameStatus::Stopped) => {
                            state.stopped.store(true, Ordering::Release);
                            let _sent = state.external_stop.try_send(()).is_ok();
                            return;
                        }
                        Some(status) if accepts_live_frame(status) => {}
                        _ => return,
                    }
                    // SAFETY: the checked sample belongs to this ScreenCaptureKit screen callback.
                    let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                        return;
                    };
                    let Ok(pixels) = copy_pixels(&buffer) else {
                        return;
                    };
                    if state.stopped.load(Ordering::Acquire) {
                        return;
                    }
                    (state.on_frame)(LiveFrame {
                        width: pixels.width,
                        height: pixels.height,
                        rgba: pixels.rgba,
                    });
                });
            }));
            if result.is_err() {
                tracing::error!(
                    "macOS ScreenCaptureKit live stream sample callback panicked; stopping stream"
                );
                let state = self.ivars();
                state.stopped.store(true, Ordering::Release);
                let _sent = state.external_stop.try_send(()).is_ok();
            }
        }
    }

    unsafe impl SCStreamDelegate for PigcodeLiveStreamOutput {
        #[unsafe(method(stream:didStopWithError:))]
        fn stream_did_stop_with_error(&self, _stream: &SCStream, error: Option<&NSError>) {
            let result = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    if let Some(err) = error {
                        tracing::debug!(
                            error = %err.localizedDescription(),
                            "macOS ScreenCaptureKit live stream stopped with error"
                        );
                    }
                    let state = self.ivars();
                    state.stopped.store(true, Ordering::Release);
                    let _sent = state.external_stop.try_send(()).is_ok();
                });
            }));
            if result.is_err() {
                tracing::error!("macOS ScreenCaptureKit didStopWithError callback panicked");
                let state = self.ivars();
                state.stopped.store(true, Ordering::Release);
                let _sent = state.external_stop.try_send(()).is_ok();
            }
        }
    }
);

impl PigcodeLiveStreamOutput {
    fn new(state: LiveOutputState) -> Retained<Self> {
        let allocated = Self::alloc().set_ivars(state);
        // SAFETY: NSObject's designated initializer needs no arguments.
        unsafe { msg_send![super(allocated), init] }
    }
}

struct RunningLiveStream {
    stream: Retained<SCStream>,
    output: Retained<PigcodeLiveStreamOutput>,
    _queue: DispatchRetained<DispatchQueue>,
}

struct MacOsWindowLiveStream {
    stopped: Arc<AtomicBool>,
    stop_tx: Mutex<Option<SyncSender<()>>>,
}

impl WindowStreamHandle for MacOsWindowLiveStream {
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(tx) = self
            .stop_tx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            let _sent = tx.try_send(()).is_ok();
        }
    }
}

impl Drop for MacOsWindowLiveStream {
    fn drop(&mut self) {
        self.stop();
    }
}

fn compute_live_stream_dimensions(
    width_points: f64,
    height_points: f64,
    scale: f64,
    max_dim: u32,
) -> (u32, u32) {
    let even_cap = (max_dim.clamp(MIN_LIVE_DIM, MAX_LIVE_DIM) & !1).max(2);
    let (w_pt, h_pt) = if width_points.is_finite()
        && height_points.is_finite()
        && width_points >= 1.0
        && height_points >= 1.0
    {
        (width_points, height_points)
    } else {
        (DEFAULT_LIVE_WIDTH_PT, DEFAULT_LIVE_HEIGHT_PT)
    };
    let safe_scale = if scale.is_finite() && scale >= 1.0 {
        scale.min(4.0)
    } else {
        1.0
    };
    let src_w = w_pt * safe_scale;
    let src_h = h_pt * safe_scale;
    let long_edge = src_w.max(src_h).max(1.0);
    let ratio = (f64::from(even_cap) / long_edge).min(1.0);
    let out_w = ((src_w * ratio).round().clamp(2.0, f64::from(even_cap)) as u32) & !1;
    let out_h = ((src_h * ratio).round().clamp(2.0, f64::from(even_cap)) as u32) & !1;
    (out_w.max(2), out_h.max(2))
}

fn teardown_sc_stream(stream: &SCStream, output: &PigcodeLiveStreamOutput) {
    let (done_tx, done_rx) = mpsc::sync_channel::<()>(1);
    let stop_handler = RcBlock::new(move |_error: *mut NSError| {
        let result = catch_unwind(AssertUnwindSafe(|| {
            autoreleasepool(|_| {
                let _sent = done_tx.try_send(()).is_ok();
            });
        }));
        if result.is_err() {
            tracing::error!("macOS ScreenCaptureKit live stream stop handler panicked");
        }
    });
    // SAFETY: `stream` and `output` remain retained on this controller thread until after
    // ScreenCaptureKit's stop completion (or bounded timeout) and output removal finish.
    unsafe {
        stream.stopCaptureWithCompletionHandler(Some(&stop_handler));
    }
    let _stopped = done_rx.recv_timeout(LIVE_STOP_TIMEOUT).is_ok();
    let output_proto: &ProtocolObject<dyn SCStreamOutput> = ProtocolObject::from_ref(output);
    // SAFETY: detaches the registered screen output before dropping `stream` and `output`.
    unsafe {
        let _removed = stream
            .removeStreamOutput_type_error(output_proto, SCStreamOutputType::Screen)
            .is_ok();
    }
}

pub(super) fn start_window_live_stream(
    window_id: u32,
    pid: u32,
    max_dim: u32,
    fps: u32,
    on_frame: Arc<dyn Fn(LiveFrame) + Send + Sync>,
) -> Result<Box<dyn WindowStreamHandle>, BackendError> {
    let fps_clamped = fps.clamp(MIN_LIVE_FPS, MAX_LIVE_FPS);
    let stopped = Arc::new(AtomicBool::new(false));
    let stopped_worker = Arc::clone(&stopped);
    let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), BackendError>>(1);
    let (stop_tx, stop_rx) = mpsc::sync_channel::<()>(1);
    let external_stop = stop_tx.clone();

    std::thread::Builder::new()
        .name("pigcode-cu-live-stream".to_owned())
        .spawn(move || {
            // Drain startup autoreleases (SCShareableContent, SCWindow arrays, etc.) before
            // parking this controller thread for the stream's lifetime.
            let setup = autoreleasepool(|_| -> Result<RunningLiveStream, BackendError> {
                let catalog = catalog()?;
                // SAFETY: `window` is retained by `catalog.0` while building the filter.
                let (filter, win_rect) = unsafe {
                    let window = catalog
                        .0
                        .windows()
                        .into_iter()
                        .find(|candidate| {
                            candidate.windowID() == window_id
                                && candidate
                                    .owningApplication()
                                    .is_some_and(|app| app.processID() == pid as i32)
                        })
                        .ok_or_else(|| {
                            BackendError::NotFound("目标窗口已关闭或进程已改变".to_owned())
                        })?;
                    let rect = window.frame();
                    let filter = SCContentFilter::initWithDesktopIndependentWindow(
                        SCContentFilter::alloc(),
                        &window,
                    );
                    (filter, rect)
                };

                let output = PigcodeLiveStreamOutput::new(LiveOutputState {
                    stopped: Arc::clone(&stopped_worker),
                    on_frame,
                    external_stop,
                });
                let output_proto: &ProtocolObject<dyn SCStreamOutput> =
                    ProtocolObject::from_ref(&*output);
                let delegate_proto: &ProtocolObject<dyn SCStreamDelegate> =
                    ProtocolObject::from_ref(&*output);
                let queue = DispatchQueue::new("dev.pigcode.computer-use.live-stream", None);

                // SAFETY: `filter`, `config`, `output`, and `queue` are valid retained objects.
                // macOS 14+ selectors are checked via `respondsToSelector` for macOS 13 safety.
                let stream = unsafe {
                    let scale = if filter.respondsToSelector(sel!(pointPixelScale)) {
                        f64::from(filter.pointPixelScale()).max(1.0)
                    } else {
                        2.0
                    };
                    let (out_w, out_h) = compute_live_stream_dimensions(
                        win_rect.size.width,
                        win_rect.size.height,
                        scale,
                        max_dim,
                    );
                    let config = SCStreamConfiguration::new();
                    config.setWidth(out_w as usize);
                    config.setHeight(out_h as usize);
                    config.setPixelFormat(kCVPixelFormatType_32BGRA);
                    config.setShowsCursor(false);
                    config.setScalesToFit(true);
                    config.setQueueDepth(3);
                    config.setMinimumFrameInterval(CMTime::new(1, fps_clamped as i32));
                    if config.respondsToSelector(sel!(setIgnoreShadowsSingleWindow:)) {
                        config.setIgnoreShadowsSingleWindow(true);
                    }
                    let stream = SCStream::initWithFilter_configuration_delegate(
                        SCStream::alloc(),
                        &filter,
                        &config,
                        Some(delegate_proto),
                    );
                    stream
                        .addStreamOutput_type_sampleHandlerQueue_error(
                            output_proto,
                            SCStreamOutputType::Screen,
                            Some(&queue),
                        )
                        .map_err(|error| capture_error(error.localizedDescription().to_string()))?;
                    stream
                };

                let (start_tx, start_rx) = mpsc::sync_channel::<Result<(), BackendError>>(1);
                let start_handler = RcBlock::new(move |error: *mut NSError| {
                    let result = catch_unwind(AssertUnwindSafe(|| {
                        autoreleasepool(|_| {
                            // SAFETY: ScreenCaptureKit supplies this error object for the callback's lifetime.
                            let res = if let Some(error) = unsafe { error.as_ref() } {
                                Err(capture_error(error.localizedDescription().to_string()))
                            } else {
                                Ok(())
                            };
                            drop(start_tx.try_send(res));
                        });
                    }));
                    if result.is_err() {
                        tracing::error!(
                            "macOS ScreenCaptureKit live stream start handler panicked"
                        );
                    }
                });
                // SAFETY: `stream`, `output`, and `queue` stay alive on this thread until after
                // teardown finishes.
                unsafe {
                    stream.startCaptureWithCompletionHandler(Some(&start_handler));
                }

                match start_rx.recv_timeout(LIVE_START_TIMEOUT) {
                    Ok(Ok(())) => Ok(RunningLiveStream {
                        stream,
                        output,
                        _queue: queue,
                    }),
                    Ok(Err(err)) => {
                        stopped_worker.store(true, Ordering::Release);
                        // SAFETY: detach output before dropping the failed stream.
                        unsafe {
                            let _removed = stream
                                .removeStreamOutput_type_error(
                                    output_proto,
                                    SCStreamOutputType::Screen,
                                )
                                .is_ok();
                        }
                        Err(err)
                    }
                    Err(_) => {
                        stopped_worker.store(true, Ordering::Release);
                        teardown_sc_stream(&stream, &output);
                        Err(capture_error("启动持久化窗口实时预览流超时"))
                    }
                }
            });

            let running = match setup {
                Ok(running) => {
                    if ready_tx.try_send(Ok(())).is_err() {
                        stopped_worker.store(true, Ordering::Release);
                        autoreleasepool(|_| {
                            teardown_sc_stream(&running.stream, &running.output);
                            drop(running);
                        });
                        return;
                    }
                    running
                }
                Err(err) => {
                    drop(ready_tx.try_send(Err(err)));
                    return;
                }
            };

            // Keep `stream`, `output`, and `_queue` alive until `stop()`, `Drop`, or
            // `SCStreamDelegate::stream_didStopWithError` signals shutdown.
            let _signaled = stop_rx.recv().is_ok();
            stopped_worker.store(true, Ordering::Release);
            autoreleasepool(|_| {
                teardown_sc_stream(&running.stream, &running.output);
                drop(running);
            });
        })
        .map_err(|err| capture_error(format!("无法启动实时预览流线程: {err}")))?;

    let total_timeout = CATALOG_TIMEOUT + LIVE_START_TIMEOUT + Duration::from_secs(1);
    match ready_rx.recv_timeout(total_timeout) {
        Ok(Ok(())) => Ok(Box::new(MacOsWindowLiveStream {
            stopped,
            stop_tx: Mutex::new(Some(stop_tx)),
        })),
        Ok(Err(err)) => {
            stopped.store(true, Ordering::Release);
            let _sent = stop_tx.try_send(()).is_ok();
            Err(err)
        }
        Err(_) => {
            stopped.store(true, Ordering::Release);
            let _sent = stop_tx.try_send(()).is_ok();
            Err(capture_error("等待持久化窗口实时预览流就绪超时"))
        }
    }
}

fn capture_error(message: impl Into<String>) -> BackendError {
    BackendError::Execution(format!("macOS ScreenCaptureKit: {}", message.into()))
}

fn catalog() -> Result<Catalog, BackendError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handler = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let caught = catch_unwind(AssertUnwindSafe(|| {
                autoreleasepool(|_| {
                    // SAFETY: ScreenCaptureKit supplies these objects for the duration of the callback.
                    let result = if let Some(error) = unsafe { error.as_ref() } {
                        Err(capture_error(error.localizedDescription().to_string()))
                    } else {
                        unsafe { Retained::retain(content) }
                            .map(Catalog)
                            .ok_or_else(|| capture_error("系统未返回可采集的窗口与显示器"))
                    };
                    drop(tx.try_send(result));
                });
            }));
            if caught.is_err() {
                tracing::error!("macOS ScreenCaptureKit catalog callback panicked");
            }
        },
    );
    // SAFETY: the framework retains the completion handler and calls it asynchronously.
    unsafe {
        SCShareableContent::getShareableContentExcludingDesktopWindows_onScreenWindowsOnly_completionHandler(
            false, false, &handler,
        );
    }
    rx.recv_timeout(CATALOG_TIMEOUT)
        .map_err(|_| capture_error("等待系统窗口列表超时"))?
}

fn filter_for(
    catalog: &SCShareableContent,
    target: CaptureTarget,
    excluded_windows: &[u32],
) -> Result<Retained<SCContentFilter>, BackendError> {
    // SAFETY: all candidates are retained by the shareable-content catalog until the filter is built.
    unsafe {
        match target {
            CaptureTarget::Display(id) => {
                let display = catalog
                    .displays()
                    .into_iter()
                    .find(|candidate| candidate.displayID() == id);
                let display =
                    display.ok_or_else(|| BackendError::NotFound("目标显示器已断开".to_owned()))?;
                let excluded: Vec<Retained<SCWindow>> = if excluded_windows.is_empty() {
                    Vec::new()
                } else {
                    catalog
                        .windows()
                        .into_iter()
                        .filter(|w| excluded_windows.contains(&w.windowID()))
                        .collect()
                };
                let excluded_arr = NSArray::from_retained_slice(&excluded);
                Ok(SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &excluded_arr,
                ))
            }
            CaptureTarget::Window { id, pid } => {
                let window = catalog.windows().into_iter().find(|candidate| {
                    candidate.windowID() == id
                        && candidate
                            .owningApplication()
                            .is_some_and(|app| app.processID() == pid as i32)
                });
                let window = window.ok_or_else(|| {
                    BackendError::NotFound("目标窗口已关闭或进程已改变".to_owned())
                })?;
                Ok(SCContentFilter::initWithDesktopIndependentWindow(
                    SCContentFilter::alloc(),
                    &window,
                ))
            }
        }
    }
}

pub(super) async fn capture(
    target: CaptureTarget,
    width_points: u32,
    height_points: u32,
    fallback_scale: f64,
    excluded_windows: Vec<u32>,
) -> Result<CapturedPixels, BackendError> {
    // SAFETY: the mach clock is monotonic and uses the same units as the source frame's displayTime.
    let after = unsafe { mach_absolute_time() };
    tokio::task::spawn_blocking(move || {
        autoreleasepool(|_| {
            capture_on_worker(
                target,
                width_points,
                height_points,
                fallback_scale,
                after,
                &excluded_windows,
            )
        })
    })
    .await
    .map_err(|error| capture_error(error.to_string()))?
}

fn capture_on_worker(
    target: CaptureTarget,
    width_points: u32,
    height_points: u32,
    fallback_scale: f64,
    after: u64,
    excluded_windows: &[u32],
) -> Result<CapturedPixels, BackendError> {
    let filter = filter_for(&catalog()?.0, target, excluded_windows)?;
    let (tx, rx) = mpsc::sync_channel(1);
    let output = PigcodeCaptureOutput::new(OutputState {
        after,
        complete: AtomicBool::new(false),
        result: tx.clone(),
    });
    let protocol = ProtocolObject::from_ref(&*output);
    let queue = DispatchQueue::new("dev.pigcode.computer-use.capture", None);
    // SAFETY: configuration and filter are valid retained objects. Selectors added in macOS 14
    // are checked at runtime so the capture still works on supported macOS 13 hosts.
    let stream = unsafe {
        let scale = if filter.respondsToSelector(sel!(pointPixelScale)) {
            f64::from(filter.pointPixelScale()).max(1.0)
        } else {
            fallback_scale
        };
        let config = SCStreamConfiguration::new();
        config.setWidth((f64::from(width_points) * scale).round().max(1.0) as usize);
        config.setHeight((f64::from(height_points) * scale).round().max(1.0) as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setShowsCursor(false);
        if matches!(target, CaptureTarget::Window { .. })
            && config.respondsToSelector(sel!(setIgnoreShadowsSingleWindow:))
        {
            config.setIgnoreShadowsSingleWindow(true);
        }
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            None,
        );
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                protocol,
                SCStreamOutputType::Screen,
                Some(&queue),
            )
            .map_err(|error| capture_error(error.localizedDescription().to_string()))?;
        stream
    };
    let handler = RcBlock::new(move |error: *mut NSError| {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            autoreleasepool(|_| {
                // SAFETY: ScreenCaptureKit supplies this error object for the callback's lifetime.
                if let Some(error) = unsafe { error.as_ref() } {
                    drop(tx.try_send(Err(capture_error(error.localizedDescription().to_string()))));
                }
            });
        }));
        if caught.is_err() {
            tracing::error!("macOS ScreenCaptureKit one-shot start handler panicked");
        }
    });
    // SAFETY: stream, callback target and sample queue live until after the stream is stopped.
    unsafe { stream.startCaptureWithCompletionHandler(Some(&handler)) };
    // The acquisition deadline applies to selecting a strictly newer frame.
    // A full Retina display can take longer to copy than a window, especially
    // on a busy host. Once the callback owns a valid frame, finish that copy.
    let result = match rx.recv_timeout(FRAME_TIMEOUT) {
        Ok(frame) => frame,
        Err(mpsc::RecvTimeoutError::Timeout)
            if output.ivars().complete.swap(true, Ordering::AcqRel) =>
        {
            rx.recv_timeout(Duration::from_secs(12))
                .unwrap_or_else(|_| Err(capture_error("读取已确认的新帧像素超时")))
        }
        Err(_) => Err(capture_error("未收到截图请求之后生成的画面，请重新观察")),
    };
    output.ivars().complete.store(true, Ordering::Release);
    let (stop_tx, stop_rx) = mpsc::sync_channel::<()>(1);
    let stop_handler = RcBlock::new(move |_error: *mut NSError| {
        let caught = catch_unwind(AssertUnwindSafe(|| {
            autoreleasepool(|_| {
                let _sent = stop_tx.try_send(()).is_ok();
            });
        }));
        if caught.is_err() {
            tracing::error!("macOS ScreenCaptureKit one-shot stop handler panicked");
        }
    });
    // SAFETY: wait briefly for ScreenCaptureKit's async stop callback and detach output before dropping
    // `stream`/`output`/`queue` so no in-flight callback races teardown.
    unsafe {
        stream.stopCaptureWithCompletionHandler(Some(&stop_handler));
    }
    let _stopped = stop_rx.recv_timeout(Duration::from_millis(500)).is_ok();
    unsafe {
        let _removed = stream
            .removeStreamOutput_type_error(protocol, SCStreamOutputType::Screen)
            .is_ok();
    }
    result
}

fn sample_frame_info(sample: &CMSampleBuffer) -> Option<(SCFrameStatus, Option<u64>)> {
    // SAFETY: the documented sample attachments are a toll-free bridged array of dictionaries.
    // `SCStreamFrameInfoStatus` and `SCStreamFrameInfoDisplayTime` hold `NSNumber` values; verify
    // dynamic types before reading.
    unsafe {
        let attachments = sample.sample_attachments_array(false)?;
        let attachments =
            &*((&*attachments as *const _) as *const NSArray<NSDictionary<NSString, NSObject>>);
        let info = attachments.firstObject()?;
        let status = info
            .objectForKey(SCStreamFrameInfoStatus)?
            .downcast::<NSNumber>()
            .ok()?;
        let status = SCFrameStatus(status.longLongValue() as isize);
        let display_time = info
            .objectForKey(SCStreamFrameInfoDisplayTime)
            .and_then(|n| n.downcast::<NSNumber>().ok())
            .map(|n| n.unsignedLongLongValue());
        Some((status, display_time))
    }
}

fn sample_frame_status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    sample_frame_info(sample).map(|(status, _)| status)
}

fn accepts_live_frame(status: SCFrameStatus) -> bool {
    matches!(status, SCFrameStatus::Complete | SCFrameStatus::Started)
}

fn is_fresh_frame(sample: &CMSampleBuffer, after: u64) -> bool {
    sample_frame_info(sample)
        .is_some_and(|(status, display_time)| accepts_frame(status, display_time, after))
}

fn accepts_frame(status: SCFrameStatus, display_time: Option<u64>, after: u64) -> bool {
    matches!(status, SCFrameStatus::Started | SCFrameStatus::Complete)
        && display_time.is_some_and(|time| time > after)
}

fn copy_pixels(buffer: &CVPixelBuffer) -> Result<CapturedPixels, BackendError> {
    let width = CVPixelBufferGetWidth(buffer);
    let height = CVPixelBufferGetHeight(buffer);
    let row_bytes = width
        .checked_mul(4)
        .ok_or_else(|| capture_error("无效的画面行大小"))?;
    let len = row_bytes
        .checked_mul(height)
        .ok_or_else(|| capture_error("无效的画面大小"))?;
    if len == 0 || CVPixelBufferGetPixelFormatType(buffer) != kCVPixelFormatType_32BGRA {
        return Err(capture_error("系统返回了空画面或不支持的像素格式"));
    }
    let stride = CVPixelBufferGetBytesPerRow(buffer);
    let read_len = (height - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .filter(|&n| n <= CVPixelBufferGetDataSize(buffer) && n <= isize::MAX as usize)
        .filter(|_| stride >= row_bytes)
        .ok_or_else(|| capture_error("系统画面的像素缓冲区尺寸无效"))?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(len)
        .map_err(|error| capture_error(error.to_string()))?;
    let flags = CVPixelBufferLockFlags::ReadOnly;
    let base_was_null;
    // SAFETY: the frame owns the buffer throughout the matching read-only lock and unlock.
    // Unlock immediately after copying rows so the IOSurface read lock is never held during swizzle.
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, flags) != 0 {
            return Err(capture_error("无法锁定画面的像素缓冲区"));
        }
        let base = CVPixelBufferGetBaseAddress(buffer).cast::<u8>();
        base_was_null = base.is_null();
        if !base_was_null {
            let pixels = std::slice::from_raw_parts(base, read_len);
            for row in 0..height {
                let offset = row * stride;
                rgba.extend_from_slice(&pixels[offset..offset + row_bytes]);
            }
        }
        let _ = CVPixelBufferUnlockBaseAddress(buffer, flags);
    }
    if base_was_null {
        return Err(capture_error("系统没有提供画面的像素数据"));
    }
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    Ok(CapturedPixels {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_new_pixel_bearing_frames_satisfy_the_request() {
        assert!(accepts_frame(SCFrameStatus::Complete, Some(12), 11));
        assert!(accepts_frame(SCFrameStatus::Started, Some(12), 11));
        assert!(!accepts_frame(SCFrameStatus::Complete, Some(11), 11));
        assert!(!accepts_frame(SCFrameStatus::Complete, Some(10), 11));
        assert!(!accepts_frame(SCFrameStatus::Complete, None, 11));
        assert!(!accepts_frame(SCFrameStatus::Idle, Some(12), 11));
        assert!(!accepts_frame(SCFrameStatus::Blank, Some(12), 11));
    }

    #[test]
    fn live_stream_accepts_continuous_complete_frames_and_rejects_idle_or_blank() {
        assert!(accepts_live_frame(SCFrameStatus::Complete));
        assert!(accepts_live_frame(SCFrameStatus::Started));
        assert!(!accepts_live_frame(SCFrameStatus::Idle));
        assert!(!accepts_live_frame(SCFrameStatus::Blank));
        assert!(!accepts_live_frame(SCFrameStatus::Suspended));
        assert!(!accepts_live_frame(SCFrameStatus::Stopped));
    }

    #[test]
    fn compute_live_stream_dimensions_produces_even_aspect_preserving_clamped_sizes() {
        assert_eq!(
            compute_live_stream_dimensions(1440.0, 900.0, 2.0, 1280),
            (1280, 800)
        );
        // Never upscales smaller windows, still rounds to even dimensions.
        assert_eq!(
            compute_live_stream_dimensions(500.0, 301.0, 1.0, 1280),
            (500, 300)
        );
        // Clamps max_dim to [128, 1920] and handles zero / non-finite fallback safely.
        assert_eq!(
            compute_live_stream_dimensions(4000.0, 2000.0, 2.0, 5000),
            (1920, 960)
        );
        assert_eq!(
            compute_live_stream_dimensions(4000.0, 2000.0, 2.0, 64),
            (128, 64)
        );
        assert_eq!(
            compute_live_stream_dimensions(0.0, 0.0, 2.0, 800),
            (800, 450)
        );
        assert_eq!(
            compute_live_stream_dimensions(f64::NAN, f64::INFINITY, f64::NAN, 501),
            (500, 280)
        );
    }

    #[test]
    fn macos_live_stream_handle_stop_and_drop_are_idempotent_and_non_blocking() {
        let stopped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::sync_channel::<()>(1);
        let handle = MacOsWindowLiveStream {
            stopped: Arc::clone(&stopped),
            stop_tx: Mutex::new(Some(tx)),
        };
        handle.stop();
        assert!(stopped.load(Ordering::Acquire));
        assert!(rx.try_recv().is_ok());
        // Second explicit stop + Drop must be no-op and never block.
        handle.stop();
        drop(handle);
        assert!(rx.try_recv().is_err());
    }
}
