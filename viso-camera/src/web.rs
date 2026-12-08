//! Cameras on the web: the stream `getUserMedia` gives, at the size, rate
//! and facing asked as ideals, or the exact device, shown by the framework's
//! hidden `<video>` ([`viso_media::web_live`]). The browser asks the user
//! the first time; a refusal is [`VideoError::Denied`]. The cameras are
//! listed by `enumerateDevices`, which answers later: a listing answers what
//! the last one found, and names them only once the user let the page
//! capture. While a tap listens, each picture the page presents is read
//! back from it as RGBA rows, which the tap is handed as BGRA.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use js_sys::{Array, Promise};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use viso_common::{PermissionState, Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use viso_media::{
    CameraChoice, CameraFacing, CameraInfo, CameraRequest, LiveSource, MediaStreams, VideoError,
};

use crate::tap::{TapFrame, TapPixels};

#[wasm_bindgen]
extern "C" {
    type MediaStream;
    #[wasm_bindgen(method, js_name = getVideoTracks)]
    fn get_video_tracks(this: &MediaStream) -> Array;

    type MediaStreamTrack;
    #[wasm_bindgen(method, js_name = getSettings)]
    fn get_settings(this: &MediaStreamTrack) -> JsValue;

    type MediaDevices;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = mediaDevices)]
    static MEDIA_DEVICES: Option<MediaDevices>;
    #[wasm_bindgen(method, catch, js_name = getUserMedia)]
    fn get_user_media(this: &MediaDevices, constraints: &JsValue) -> Result<Promise, JsValue>;
    #[wasm_bindgen(method, catch, js_name = enumerateDevices)]
    fn enumerate_devices(this: &MediaDevices) -> Result<Promise, JsValue>;

    #[wasm_bindgen(method, js_name = getTracks)]
    fn get_tracks(this: &MediaStream) -> Array;
    #[wasm_bindgen(method)]
    fn stop(this: &MediaStreamTrack);

    type Permissions;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = permissions)]
    static PERMISSIONS: Option<Permissions>;
    #[wasm_bindgen(method, catch)]
    fn query(this: &Permissions, descriptor: &JsValue) -> Result<Promise, JsValue>;

    type PermissionStatus;
    #[wasm_bindgen(method, getter)]
    fn state(this: &PermissionStatus) -> String;
}

/// A camera's streams, asked of the browser.
struct Streams {
    /// What `getUserMedia` is asked for.
    constraints: JsValue,
    /// Which way the camera asked for faces, where the request says.
    asked: Option<CameraFacing>,
    /// The browser's answer to the last ask, until taken.
    answer: Rc<RefCell<Option<Result<JsValue, JsValue>>>>,
    on_stream: Closure<dyn FnMut(JsValue)>,
    on_refusal: Closure<dyn FnMut(JsValue)>,
    /// Which way the camera of the stream answered last faces.
    facing: Option<CameraFacing>,
    /// The BGRA rows of the picture a tap is handed, reused.
    bgra: Vec<u8>,
}

impl Streams {
    /// The streams `request` asks for.
    fn new(request: &CameraRequest) -> Streams {
        let set = |object: &js_sys::Object, key: &str, value: &JsValue| {
            let _ = js_sys::Reflect::set(object, &JsValue::from_str(key), value);
        };
        let ideal = |value: &JsValue| {
            let object = js_sys::Object::new();
            set(&object, "ideal", value);
            object
        };
        let video = js_sys::Object::new();
        set(&video, "width", &ideal(&request.width.max(1).into()));
        set(&video, "height", &ideal(&request.height.max(1).into()));
        set(
            &video,
            "frameRate",
            &ideal(&request.frame_rate.max(1).into()),
        );
        let asked = match &request.camera {
            CameraChoice::Default => None,
            CameraChoice::Facing(facing) => Some(*facing),
            CameraChoice::Id(id) => {
                let exact = js_sys::Object::new();
                set(&exact, "exact", &JsValue::from_str(id));
                set(&video, "deviceId", &exact);
                None
            }
        };
        let mode = match asked {
            Some(CameraFacing::Front) => Some("user"),
            Some(CameraFacing::Back) => Some("environment"),
            Some(CameraFacing::External) | None => None,
        };
        if let Some(mode) = mode {
            set(&video, "facingMode", &ideal(&JsValue::from_str(mode)));
        }
        let constraints = js_sys::Object::new();
        set(&constraints, "video", &video);
        set(&constraints, "audio", &JsValue::FALSE);
        let answer = Rc::new(RefCell::new(None));
        let on_stream = {
            let answer = Rc::clone(&answer);
            Closure::<dyn FnMut(JsValue)>::new(move |stream: JsValue| {
                *answer.borrow_mut() = Some(Ok(stream));
            })
        };
        let on_refusal = {
            let answer = Rc::clone(&answer);
            Closure::<dyn FnMut(JsValue)>::new(move |error: JsValue| {
                *answer.borrow_mut() = Some(Err(error));
            })
        };
        Streams {
            constraints: constraints.into(),
            asked,
            answer,
            on_stream,
            on_refusal,
            facing: None,
            bgra: Vec::new(),
        }
    }
}

impl MediaStreams for Streams {
    fn ask(&mut self) {
        let asked = MEDIA_DEVICES.with(|devices| {
            let promise = devices.as_ref()?.get_user_media(&self.constraints).ok()?;
            let _ = promise.then2(&self.on_stream, &self.on_refusal);
            Some(())
        });
        if asked.is_none() {
            *self.answer.borrow_mut() = Some(Err(JsValue::from_str("NotFoundError")));
        }
    }

    fn answer(&mut self) -> Option<Result<JsValue, VideoError>> {
        let answer = self.answer.borrow_mut().take()?;
        if let Ok(stream) = &answer {
            self.facing = self.facing(stream);
        }
        Some(answer.map_err(refusal))
    }

    /// As the stream's track says, else as asked, else toward the user, as
    /// a computer's own camera does.
    fn facing(&self, stream: &JsValue) -> Option<CameraFacing> {
        let stream: &MediaStream = stream.unchecked_ref();
        let track: Option<MediaStreamTrack> = stream.get_video_tracks().get(0).dyn_into().ok();
        let said = track.and_then(|track| {
            js_sys::Reflect::get(&track.get_settings(), &JsValue::from_str("facingMode"))
                .ok()?
                .as_string()
        });
        Some(match said.as_deref() {
            Some("user") => CameraFacing::Front,
            Some("environment") => CameraFacing::Back,
            Some(_) => CameraFacing::External,
            None => self.asked.unwrap_or(CameraFacing::Front),
        })
    }

    fn reads_pictures(&self) -> bool {
        crate::tap::tapping()
    }

    /// Hands the taps the picture as BGRA, as every other platform does.
    fn picture(&mut self, rows: &[u8], stride: usize, width: u32, height: u32, time: Duration) {
        let row = width as usize * 4;
        self.bgra.resize(row * height as usize, 0);
        for (to, from) in self.bgra.chunks_exact_mut(row).zip(rows.chunks(stride)) {
            let Some(from) = from.get(..row) else { return };
            for (t, f) in to
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(from.as_chunks::<4>().0)
            {
                *t = [f[2], f[1], f[0], f[3]];
            }
        }
        crate::tap::hand(&TapFrame {
            width,
            height,
            pixels: TapPixels::Bgra {
                data: &self.bgra,
                stride: row,
            },
            time,
            facing: self.facing,
        });
    }
}

/// The error a refused `getUserMedia` stands for.
fn refusal(error: JsValue) -> VideoError {
    let name = js_sys::Reflect::get(&error, &JsValue::from_str("name"))
        .ok()
        .and_then(|name| name.as_string())
        .or_else(|| error.as_string())
        .unwrap_or_default();
    match name.as_str() {
        "NotAllowedError" | "SecurityError" => VideoError::Denied,
        "NotFoundError" | "OverconstrainedError" => VideoError::Open("no such camera".into()),
        _ => VideoError::Open(format!("the camera cannot be opened: {name}")),
    }
}

thread_local! {
    /// The leave to use the cameras as last heard from a request, for a
    /// browser whose Permissions API cannot tell.
    static HEARD: std::cell::Cell<PermissionState> =
        const { std::cell::Cell::new(PermissionState::Prompt) };
}

/// Where the leave to use the cameras stands, as the Permissions API tells
/// it; where the browser has no `camera` permission to query, as last
/// heard.
pub(crate) fn permission() -> Reply<PermissionState> {
    if MEDIA_DEVICES.with(Option::is_none) {
        return Reply::err(ServiceError::Unsupported);
    }
    let (completer, reply) = reply();
    spawn_local(async move { completer.complete(Ok(state().await)) });
    reply
}

async fn state() -> PermissionState {
    let descriptor = js_sys::Object::new();
    let _ = js_sys::Reflect::set(
        &descriptor,
        &JsValue::from_str("name"),
        &JsValue::from_str("camera"),
    );
    let asked = PERMISSIONS.with(|permissions| permissions.as_ref()?.query(&descriptor).ok());
    let Some(asked) = asked else {
        return HEARD.with(std::cell::Cell::get);
    };
    match JsFuture::from(asked).await {
        Ok(status) => match status.unchecked_into::<PermissionStatus>().state().as_str() {
            "granted" => PermissionState::Granted,
            "denied" => PermissionState::Denied,
            _ => PermissionState::Prompt,
        },
        Err(_) => HEARD.with(std::cell::Cell::get),
    }
}

/// Asks through `getUserMedia` while the leave is undecided, the stream
/// stopped at once; browsers prompt only on a page the user has touched
/// where they insist on that.
pub(crate) fn request_permission() -> Reply<PermissionState> {
    if MEDIA_DEVICES.with(Option::is_none) {
        return Reply::err(ServiceError::Unsupported);
    }
    let (completer, reply) = reply();
    spawn_local(async move {
        let answer = match state().await {
            PermissionState::Prompt => ask().await,
            settled => Ok(settled),
        };
        completer.complete(answer);
    });
    reply
}

async fn ask() -> ServiceResult<PermissionState> {
    let constraints = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&constraints, &JsValue::from_str("video"), &JsValue::TRUE);
    let asked = MEDIA_DEVICES.with(|devices| {
        devices
            .as_ref()
            .map(|devices| devices.get_user_media(&constraints))
    });
    let asked = match asked {
        Some(Ok(asked)) => asked,
        Some(Err(error)) => return Err(ServiceError::Failed(format!("{error:?}"))),
        None => return Err(ServiceError::Unsupported),
    };
    let answer = match JsFuture::from(asked).await {
        Ok(stream) => {
            for track in stream.unchecked_into::<MediaStream>().get_tracks().iter() {
                track.unchecked_into::<MediaStreamTrack>().stop();
            }
            Ok(PermissionState::Granted)
        }
        Err(error) => match refusal(error) {
            VideoError::Denied => Ok(PermissionState::Denied),
            VideoError::Open(reason) if reason == "no such camera" => {
                Err(ServiceError::Unsupported)
            }
            other => Err(ServiceError::Failed(other.to_string())),
        },
    };
    if let Ok(state) = answer {
        HEARD.with(|heard| heard.set(state));
    }
    answer
}

/// Opens the camera `request` asks for, its stream asked for at once.
pub(crate) fn open(request: &CameraRequest) -> Result<Box<dyn LiveSource>, VideoError> {
    if MEDIA_DEVICES.with(Option::is_none) {
        return Err(VideoError::Unsupported);
    }
    viso_media::web_live(Box::new(Streams::new(request)))
}

thread_local! {
    /// The cameras the last listing found, and whether one is under way.
    static LISTED: Rc<RefCell<(Vec<CameraInfo>, bool)>> = Rc::default();
}

/// The cameras the last listing found; a new one starts, its answer kept
/// for the next call.
pub(crate) fn cameras() -> Vec<CameraInfo> {
    let listed = LISTED.with(Rc::clone);
    if !std::mem::replace(&mut listed.borrow_mut().1, true) {
        let found = Rc::clone(&listed);
        let on_devices = Closure::once(move |devices: JsValue| {
            let devices: Array = devices.unchecked_into();
            let get = |device: &JsValue, key: &str| {
                js_sys::Reflect::get(device, &JsValue::from_str(key))
                    .ok()
                    .and_then(|v| v.as_string())
                    .unwrap_or_default()
            };
            let cameras = devices
                .iter()
                .filter(|device| get(device, "kind") == "videoinput")
                .map(|device| {
                    let name = get(&device, "label");
                    CameraInfo {
                        id: get(&device, "deviceId"),
                        facing: crate::mode::facing_by_name(&name),
                        name,
                    }
                })
                .collect();
            *found.borrow_mut() = (cameras, false);
        });
        let started = MEDIA_DEVICES.with(|devices| {
            let promise = devices.as_ref()?.enumerate_devices().ok()?;
            let _ = promise.then(&on_devices);
            Some(())
        });
        if started.is_some() {
            on_devices.forget();
        } else {
            listed.borrow_mut().1 = false;
        }
    }
    listed.borrow().0.clone()
}
