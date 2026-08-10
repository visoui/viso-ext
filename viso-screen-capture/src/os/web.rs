//! The web: `getDisplayMedia`. The browser asks the user what to share,
//! so the one source listed stands for that choice. The stream plays into
//! a video element off the page, and on a timer at the rate asked each
//! new picture is drawn into a canvas and read back, its RGBA turned BGRA.
//! The call must come from a user's gesture, as browsers require.

use std::cell::RefCell;
use std::rc::Rc;

use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};
use web_sys::{
    CanvasRenderingContext2d, DisplayMediaStreamConstraints, HtmlCanvasElement, HtmlVideoElement,
    MediaStream, MediaStreamTrack,
};

use crate::{
    Capture, CaptureOptions, CaptureSource, Frame, OnFrame, PermissionState, Reply, Running,
    ServiceError, ServiceResult, SourceKind,
};

pub(crate) fn sources() -> Reply<Vec<CaptureSource>> {
    Reply::ready(Ok(vec![CaptureSource {
        id: "web:display".into(),
        name: "A screen, window or tab the browser asks for".into(),
        kind: SourceKind::Display,
        width: 0,
        height: 0,
    }]))
}

struct State {
    on_frame: Option<OnFrame>,
    stream: Option<MediaStream>,
    timer: Option<i32>,
    error: Option<ServiceError>,
    _tick: Option<Closure<dyn FnMut()>>,
}

struct Shared(Rc<RefCell<State>>);

impl Running for Shared {
    fn error(&self) -> Option<ServiceError> {
        self.0.borrow().error.clone()
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        let mut s = self.0.borrow_mut();
        s.on_frame = None;
        if let (Some(timer), Some(window)) = (s.timer.take(), web_sys::window()) {
            window.clear_interval_with_handle(timer);
        }
        if let Some(stream) = s.stream.take() {
            for track in stream.get_tracks().iter() {
                if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
                    track.stop();
                }
            }
        }
        s._tick = None;
    }
}

fn js_error(e: JsValue) -> ServiceError {
    let name = js_sys::Reflect::get(&e, &"name".into())
        .ok()
        .and_then(|n| n.as_string())
        .unwrap_or_default();
    match name.as_str() {
        "NotAllowedError" => ServiceError::Denied,
        "AbortError" => ServiceError::Cancelled,
        _ => ServiceError::Failed(
            js_sys::Reflect::get(&e, &"message".into())
                .ok()
                .and_then(|m| m.as_string())
                .unwrap_or(name),
        ),
    }
}

pub(crate) fn start(
    _source: &CaptureSource,
    options: CaptureOptions,
    on_frame: OnFrame,
) -> ServiceResult<Capture> {
    let window = web_sys::window().ok_or(ServiceError::Unsupported)?;
    let devices = window
        .navigator()
        .media_devices()
        .map_err(|_| ServiceError::Unsupported)?;
    let constraints = DisplayMediaStreamConstraints::new();
    constraints.set_video(&JsValue::TRUE);
    let promise = devices
        .get_display_media_with_constraints(&constraints)
        .map_err(js_error)?;
    let state = Rc::new(RefCell::new(State {
        on_frame: Some(on_frame),
        stream: None,
        timer: None,
        error: None,
        _tick: None,
    }));
    let weak = Rc::downgrade(&state);
    wasm_bindgen_futures::spawn_local(async move {
        let result = wasm_bindgen_futures::JsFuture::from(promise).await;
        let Some(state) = weak.upgrade() else {
            // Dropped while the user chose: let the stream go at once.
            if let Ok(stream) = result.and_then(|s| s.dyn_into::<MediaStream>()) {
                for track in stream.get_tracks().iter() {
                    if let Ok(track) = track.dyn_into::<MediaStreamTrack>() {
                        track.stop();
                    }
                }
            }
            return;
        };
        let stream = match result.and_then(|s| s.dyn_into::<MediaStream>()) {
            Ok(stream) => stream,
            Err(e) => {
                state.borrow_mut().error = Some(js_error(e));
                return;
            }
        };
        if let Err(e) = run(&state, stream, options) {
            state.borrow_mut().error = Some(e);
        }
    });
    Ok(Capture::new(Shared(state)))
}

fn run(
    state: &Rc<RefCell<State>>,
    stream: MediaStream,
    options: CaptureOptions,
) -> ServiceResult<()> {
    let fail = |_| ServiceError::Failed("the page could not make a video or canvas".into());
    let window = web_sys::window().ok_or(ServiceError::Unsupported)?;
    let document = window.document().ok_or(ServiceError::Unsupported)?;
    let video: HtmlVideoElement = document
        .create_element("video")
        .map_err(fail)?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)?;
    video.set_muted(true);
    video.set_src_object(Some(&stream));
    let _ = video.play();
    let canvas: HtmlCanvasElement = document
        .create_element("canvas")
        .map_err(fail)?
        .dyn_into()
        .map_err(|_| ServiceError::Unsupported)?;
    let context: CanvasRenderingContext2d = canvas
        .get_context("2d")
        .ok()
        .flatten()
        .and_then(|c| c.dyn_into().ok())
        .ok_or(ServiceError::Unsupported)?;
    let weak = Rc::downgrade(state);
    let mut last_time = -1.0;
    let mut pixels = Vec::new();
    let tick = Closure::<dyn FnMut()>::new(move || {
        let Some(state) = weak.upgrade() else { return };
        let (vw, vh) = (video.video_width(), video.video_height());
        let now = video.current_time();
        if vw == 0 || vh == 0 || now == last_time {
            return;
        }
        last_time = now;
        let (w, h) = options.fit(vw, vh);
        if canvas.width() != w || canvas.height() != h {
            canvas.set_width(w);
            canvas.set_height(h);
        }
        if context
            .draw_image_with_html_video_element_and_dw_and_dh(&video, 0.0, 0.0, w.into(), h.into())
            .is_err()
        {
            return;
        }
        let Ok(image) = context.get_image_data(0.0, 0.0, w.into(), h.into()) else {
            return;
        };
        pixels.clear();
        pixels.extend_from_slice(&image.data());
        for px in pixels.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
        let mut s = state.borrow_mut();
        if let Some(on_frame) = s.on_frame.as_mut() {
            on_frame(&Frame {
                width: w,
                height: h,
                stride: w as usize * 4,
                pixels: &pixels,
                time_ns: crate::now_ns(),
            });
        }
    });
    let every = (1000 / options.frame_rate.max(1)).max(1) as i32;
    let timer = window
        .set_interval_with_callback_and_timeout_and_arguments_0(
            tick.as_ref().unchecked_ref(),
            every,
        )
        .map_err(js_error)?;
    let mut s = state.borrow_mut();
    s.stream = Some(stream);
    s.timer = Some(timer);
    s._tick = Some(tick);
    Ok(())
}

pub(crate) fn permission() -> PermissionState {
    PermissionState::Prompt
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::ready(Ok(PermissionState::Prompt))
}
