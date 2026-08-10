//! macOS: ScreenCaptureKit. The shareable content is asked for, the display
//! or window found in it, and a stream of BGRA pixel buffers started into
//! an output object on a serial queue, where each frame is read in place.
//!
//! Starting is asynchronous: [`start`] answers at once and the stream runs
//! once the content arrives; a failure to start shows through
//! [`Capture::error`](crate::Capture::error).

use std::sync::{Arc, Mutex};

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, ClassType, DefinedClass, define_class, msg_send};
use objc2_core_graphics::{CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess};
use objc2_core_media::{CMSampleBuffer, CMTime, CMTimeFlags};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetHeight, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
};
use objc2_foundation::NSError;
use objc2_screen_capture_kit::{
    SCContentFilter, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamOutput,
    SCStreamOutputType,
};

use crate::{
    Capture, CaptureOptions, CaptureSource, Frame, OnFrame, PermissionState, Reply, Running,
    ServiceError, ServiceResult, SourceKind,
};

/// What the output and the capture share: the callback, taken away when
/// the capture is dropped, and any error.
struct Shared {
    on_frame: Mutex<Option<OnFrame>>,
    error: Mutex<Option<ServiceError>>,
    stream: Mutex<Option<Retained<SCStream>>>,
    /// Holds the output alive while the stream may call it.
    output: Mutex<Option<Retained<Output>>>,
}

// SAFETY: ScreenCaptureKit hands the stream's callbacks to its own queues
// and takes `stopCapture` from any thread; the stream and its output are
// reached only under their mutexes, and their retain counts are atomic.
unsafe impl Send for Shared {}
// SAFETY: as for `Send`: every field is behind a mutex.
unsafe impl Sync for Shared {}

impl Shared {
    fn fail(&self, error: ServiceError) {
        *self.error.lock().unwrap_or_else(|e| e.into_inner()) = Some(error);
    }
}

define_class!(
    // SAFETY: `NSObject` has no subclassing requirements; the ivars are
    // reached only through shared references.
    #[unsafe(super(NSObject))]
    #[name = "VisoScreenCaptureOutput"]
    #[ivars = Arc<Shared>]
    struct Output;

    // SAFETY: `NSObjectProtocol` has no requirements of its own.
    unsafe impl NSObjectProtocol for Output {}

    // SAFETY: the method has the signature the protocol declares.
    unsafe impl SCStreamOutput for Output {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        unsafe fn output(
            &self,
            _stream: &SCStream,
            sample: &CMSampleBuffer,
            kind: SCStreamOutputType,
        ) {
            if kind != SCStreamOutputType::Screen {
                return;
            }
            // SAFETY: the sample the stream hands over for the call.
            let Some(buffer) = (unsafe { sample.image_buffer() }) else {
                return;
            };
            let mut on_frame = self.ivars().on_frame.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(on_frame) = on_frame.as_mut() {
                deliver(&buffer, on_frame);
            }
        }
    }
);

/// Hands `buffer`'s pixels to `on_frame`, locked for the call.
fn deliver(buffer: &CVPixelBuffer, on_frame: &mut OnFrame) {
    // SAFETY: the buffer is locked read-only around the read, its base
    // address valid for `stride * height` bytes while locked.
    unsafe {
        if CVPixelBufferLockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly) != 0 {
            return;
        }
        let base = CVPixelBufferGetBaseAddress(buffer);
        let (width, height) = (
            CVPixelBufferGetWidth(buffer),
            CVPixelBufferGetHeight(buffer),
        );
        let stride = CVPixelBufferGetBytesPerRow(buffer);
        if !base.is_null() && width > 0 && height > 0 {
            let pixels = std::slice::from_raw_parts(base.cast::<u8>(), stride * height);
            on_frame(&Frame {
                width: width as u32,
                height: height as u32,
                stride,
                pixels,
                time_ns: crate::now_ns(),
            });
        }
        CVPixelBufferUnlockBaseAddress(buffer, CVPixelBufferLockFlags::ReadOnly);
    }
}

impl Output {
    fn new(shared: Arc<Shared>) -> Retained<Output> {
        let this = Output::alloc().set_ivars(shared);
        // SAFETY: `NSObject`'s `init` on the allocated instance.
        unsafe { msg_send![super(this), init] }
    }
}

/// Asks for the shareable content and hands it to `then`, on whatever
/// thread ScreenCaptureKit answers on.
fn content(then: impl FnOnce(Result<Retained<SCShareableContent>, ServiceError>) + 'static) {
    let then = std::cell::Cell::new(Some(then));
    let block = RcBlock::new(
        move |content: *mut SCShareableContent, error: *mut NSError| {
            let Some(then) = then.take() else { return };
            // SAFETY: ScreenCaptureKit hands a live content or error for the
            // call; retaining keeps it past it.
            let result = unsafe {
                match (Retained::retain(content), error.as_ref()) {
                    (Some(content), _) => Ok(content),
                    (None, Some(error)) => Err(if error.code() == -3801 {
                        ServiceError::Denied
                    } else {
                        ServiceError::Failed(error.localizedDescription().to_string())
                    }),
                    (None, None) => Err(ServiceError::Failed("no shareable content".into())),
                }
            };
            then(result);
        },
    );
    // SAFETY: the block is copied by ScreenCaptureKit and outlives the call.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&block) };
}

pub(crate) fn sources() -> Reply<Vec<CaptureSource>> {
    let (done, reply) = viso_common::reply();
    content(move |content| {
        done.complete(content.map(|content| {
            let mut out = Vec::new();
            // SAFETY: plain property reads of the content's objects.
            unsafe {
                for (i, d) in content.displays().iter().enumerate() {
                    out.push(CaptureSource {
                        id: format!("display:{}", d.displayID()),
                        name: format!("Display {}", i + 1),
                        kind: SourceKind::Display,
                        width: d.width().max(0) as u32,
                        height: d.height().max(0) as u32,
                    });
                }
                for w in content.windows().iter() {
                    if !w.isOnScreen() || w.windowLayer() != 0 {
                        continue;
                    }
                    let app = w
                        .owningApplication()
                        .map(|a| a.applicationName().to_string())
                        .unwrap_or_default();
                    let title = w.title().map(|t| t.to_string()).unwrap_or_default();
                    let frame = w.frame();
                    out.push(CaptureSource {
                        id: format!("window:{}", w.windowID()),
                        name: match (app.is_empty(), title.is_empty()) {
                            (false, false) => format!("{app} — {title}"),
                            (false, true) => app,
                            _ => title,
                        },
                        kind: SourceKind::Window,
                        width: frame.size.width.max(0.0) as u32,
                        height: frame.size.height.max(0.0) as u32,
                    });
                }
            }
            out
        }));
    });
    reply
}

struct Stream {
    shared: Arc<Shared>,
}

impl Running for Stream {
    fn error(&self) -> Option<ServiceError> {
        self.shared
            .error
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // Taken under the lock the output calls under, so no frame comes
        // after this.
        self.shared
            .on_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(stream) = self
            .shared
            .stream
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            // SAFETY: the stream this capture started; stopping is
            // asynchronous, the output kept alive by the stream until then.
            unsafe { stream.stopCaptureWithCompletionHandler(None) };
        }
    }
}

/// Builds and starts the stream for `source` in `content`.
fn begin(
    shared: &Arc<Shared>,
    content: &SCShareableContent,
    source: &CaptureSource,
    options: CaptureOptions,
) -> Result<(), ServiceError> {
    let missing = || ServiceError::Failed("the source is gone".into());
    let (kind, id) = source.id.split_once(':').ok_or_else(missing)?;
    let id: u32 = id.parse().map_err(|_| missing())?;
    // SAFETY: ScreenCaptureKit objects made and configured before the
    // stream starts; the output and queue outlive it.
    unsafe {
        let (filter, size, scale) = match kind {
            "display" => {
                let display = content
                    .displays()
                    .iter()
                    .find(|d| d.displayID() == id)
                    .ok_or_else(missing)?;
                let filter = SCContentFilter::initWithDisplay_excludingWindows(
                    SCContentFilter::alloc(),
                    &display,
                    &objc2_foundation::NSArray::new(),
                );
                let size = (display.width() as f64, display.height() as f64);
                (filter, size, 0.0)
            }
            "window" => {
                let window = content
                    .windows()
                    .iter()
                    .find(|w| w.windowID() == id)
                    .ok_or_else(missing)?;
                let filter = SCContentFilter::initWithDesktopIndependentWindow(
                    SCContentFilter::alloc(),
                    &window,
                );
                let frame = window.frame();
                (filter, (frame.size.width, frame.size.height), 0.0)
            }
            _ => return Err(missing()),
        };
        let mut scale: f64 = scale;
        let responds: bool = msg_send![
            SCContentFilter::class(),
            instancesRespondToSelector: objc2::sel!(pointPixelScale)
        ];
        if responds {
            scale = f64::from(filter.pointPixelScale());
        }
        if scale <= 0.0 {
            scale = 2.0;
        }
        let (w, h) = options.fit(
            (size.0 * scale).round() as u32,
            (size.1 * scale).round() as u32,
        );
        let config = SCStreamConfiguration::new();
        config.setWidth(w as usize);
        config.setHeight(h as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setShowsCursor(options.cursor);
        config.setQueueDepth(3);
        config.setMinimumFrameInterval(CMTime {
            value: 1,
            timescale: options.frame_rate.max(1) as i32,
            flags: CMTimeFlags::Valid,
            epoch: 0,
        });
        let stream = SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            None,
        );
        let output = Output::new(Arc::clone(shared));
        let queue: DispatchRetained<DispatchQueue> =
            DispatchQueue::new("dev.viso.screen-capture", None);
        stream
            .addStreamOutput_type_sampleHandlerQueue_error(
                ProtocolObject::from_ref(&*output),
                SCStreamOutputType::Screen,
                Some(&queue),
            )
            .map_err(|e| ServiceError::Failed(e.localizedDescription().to_string()))?;
        let weak = Arc::downgrade(shared);
        let started = RcBlock::new(move |error: *mut NSError| {
            if let (Some(shared), Some(error)) = (weak.upgrade(), error.as_ref()) {
                shared.fail(ServiceError::Failed(
                    error.localizedDescription().to_string(),
                ));
            }
        });
        stream.startCaptureWithCompletionHandler(Some(&started));
        *shared.output.lock().unwrap_or_else(|e| e.into_inner()) = Some(output);
        *shared.stream.lock().unwrap_or_else(|e| e.into_inner()) = Some(stream);
    }
    Ok(())
}

pub(crate) fn start(
    source: &CaptureSource,
    options: CaptureOptions,
    on_frame: OnFrame,
) -> ServiceResult<Capture> {
    let shared = Arc::new(Shared {
        on_frame: Mutex::new(Some(on_frame)),
        error: Mutex::new(None),
        stream: Mutex::new(None),
        output: Mutex::new(None),
    });
    let (weak, source) = (Arc::downgrade(&shared), source.clone());
    content(move |content| {
        let Some(shared) = weak.upgrade() else { return };
        // A capture dropped while the content was coming starts nothing.
        if shared
            .on_frame
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_none()
        {
            return;
        }
        if let Err(e) = content.and_then(|c| begin(&shared, &c, &source, options)) {
            shared.fail(e);
        }
    });
    Ok(Capture::new(Stream { shared }))
}

pub(crate) fn permission() -> PermissionState {
    if CGPreflightScreenCaptureAccess() {
        PermissionState::Granted
    } else {
        PermissionState::Prompt
    }
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::ready(Ok(if CGRequestScreenCaptureAccess() {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }))
}
