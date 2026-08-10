//! The web: `navigator.geolocation`, and the Permissions API for where the
//! leave stands. The browser asks the user the first time a position is
//! asked for; a request asks through a position that takes no time, which
//! the browser starts timing only once the user answered. Watches filter by
//! distance in the crate, the browser having no such setting.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, SystemTime};

use js_sys::{Function, Object, Promise, Reflect};
use viso_common::{Completer, PermissionState, Reply, ServiceError, ServiceResult, reply};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

#[wasm_bindgen]
extern "C" {
    type Geolocation;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = geolocation)]
    static GEOLOCATION: Option<Geolocation>;
    #[wasm_bindgen(method, catch, js_name = getCurrentPosition)]
    fn get_current_position(
        this: &Geolocation,
        success: &Function,
        error: &Function,
        options: &Object,
    ) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = watchPosition)]
    fn watch_position(
        this: &Geolocation,
        success: &Function,
        error: &Function,
        options: &Object,
    ) -> Result<i32, JsValue>;
    #[wasm_bindgen(method, js_name = clearWatch)]
    fn clear_watch(this: &Geolocation, id: i32);

    type Permissions;
    #[wasm_bindgen(thread_local_v2, js_namespace = navigator, js_name = permissions)]
    static PERMISSIONS: Option<Permissions>;
    #[wasm_bindgen(method, catch)]
    fn query(this: &Permissions, descriptor: &Object) -> Result<Promise, JsValue>;

    type PermissionStatus;
    #[wasm_bindgen(method, getter)]
    fn state(this: &PermissionStatus) -> String;
}

// `GeolocationPositionError` codes.
const PERMISSION_DENIED: u32 = 1;
const TIMEOUT: u32 = 3;

fn get(object: &JsValue, key: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(key)).unwrap_or(JsValue::UNDEFINED)
}

fn set(object: &Object, key: &str, value: &JsValue) {
    let _ = Reflect::set(object, &JsValue::from_str(key), value);
}

/// The options of a position: fine or not, its time, and the oldest cached
/// fix it takes, in milliseconds.
fn options(accuracy: LocationAccuracy, timeout: f64, age: f64) -> Object {
    let options = Object::new();
    let fine = !matches!(
        accuracy,
        LocationAccuracy::Lowest | LocationAccuracy::Low | LocationAccuracy::Medium
    );
    set(&options, "enableHighAccuracy", &JsValue::from_bool(fine));
    set(&options, "timeout", &JsValue::from_f64(timeout));
    set(&options, "maximumAge", &JsValue::from_f64(age));
    options
}

/// A `GeolocationPosition` as a position.
fn position(fix: &JsValue) -> Position {
    let coords = get(fix, "coords");
    let number = |key: &str| get(&coords, key).as_f64().filter(|value| value.is_finite());
    let mut position = Position::new(
        number("latitude").unwrap_or(0.0),
        number("longitude").unwrap_or(0.0),
    );
    position.accuracy = number("accuracy").unwrap_or(0.0).max(0.0);
    position.altitude = number("altitude");
    position.altitude_accuracy = number("altitudeAccuracy");
    position.heading = number("heading");
    position.speed = number("speed");
    if let Some(millis) = get(fix, "timestamp").as_f64().filter(|m| *m > 0.0) {
        position.timestamp = SystemTime::UNIX_EPOCH + Duration::from_secs_f64(millis / 1000.0);
    }
    position
}

/// A `GeolocationPositionError` as a service error.
fn failure(error: &JsValue) -> ServiceError {
    match get(error, "code").as_f64().map(|code| code as u32) {
        Some(PERMISSION_DENIED) => ServiceError::Denied,
        Some(TIMEOUT) => ServiceError::TimedOut,
        _ => ServiceError::Failed(
            get(error, "message")
                .as_string()
                .filter(|message| !message.is_empty())
                .unwrap_or_else(|| "the position is unavailable".into()),
        ),
    }
}

fn available() -> bool {
    GEOLOCATION.with(Option::is_some)
}

/// Ask for one position, answered through `answer` once.
fn locate(options: &Object, answer: impl FnOnce(Result<JsValue, JsValue>) + 'static) {
    let answer = std::rc::Rc::new(RefCell::new(Some(answer)));
    let fixed = answer.clone();
    let success = Closure::once_into_js(move |fix: JsValue| {
        if let Some(answer) = fixed.borrow_mut().take() {
            answer(Ok(fix));
        }
    });
    let failed = answer.clone();
    let error = Closure::once_into_js(move |error: JsValue| {
        if let Some(answer) = failed.borrow_mut().take() {
            answer(Err(error));
        }
    });
    let asked = GEOLOCATION.with(|geolocation| match geolocation {
        Some(geolocation) => geolocation.get_current_position(
            success.unchecked_ref(),
            error.unchecked_ref(),
            options,
        ),
        None => Err(JsValue::UNDEFINED),
    });
    if let Err(thrown) = asked
        && let Some(answer) = answer.borrow_mut().take()
    {
        answer(Err(thrown));
    }
}

/// Where the leave stands, as the Permissions API tells it; a browser
/// without it prompts when asked, which counts as undecided.
async fn state() -> ServiceResult<PermissionState> {
    if !available() {
        return Err(ServiceError::Unsupported);
    }
    let descriptor = Object::new();
    set(&descriptor, "name", &JsValue::from_str("geolocation"));
    let asked = PERMISSIONS.with(|permissions| permissions.as_ref()?.query(&descriptor).ok());
    let Some(asked) = asked else {
        return Ok(PermissionState::Prompt);
    };
    Ok(match JsFuture::from(asked).await {
        Ok(status) => match status.unchecked_into::<PermissionStatus>().state().as_str() {
            "granted" => PermissionState::Granted,
            "denied" => PermissionState::Denied,
            _ => PermissionState::Prompt,
        },
        Err(_) => PermissionState::Prompt,
    })
}

pub(crate) fn permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    spawn_local(async move { completer.complete(state().await) });
    reply
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    spawn_local(async move {
        match state().await {
            Ok(PermissionState::Prompt) => ask(completer),
            settled => completer.complete(settled),
        }
    });
    reply
}

/// Ask through a position that takes no time once the user answered: a
/// refusal is denied, anything else means the user allowed it, or left the
/// question open.
fn ask(completer: Completer<PermissionState>) {
    let options = options(LocationAccuracy::Low, 0.0, f64::INFINITY);
    locate(&options, move |answer| {
        let refused = matches!(&answer, Err(error) if failure(error) == ServiceError::Denied);
        if refused {
            return completer.complete(Ok(PermissionState::Denied));
        }
        spawn_local(async move {
            completer.complete(match state().await {
                Ok(PermissionState::Prompt) if answer.is_ok() => Ok(PermissionState::Granted),
                settled => settled,
            })
        });
    });
}

pub(crate) fn service_enabled() -> Reply<bool> {
    Reply::ready(Ok(available()))
}

pub(crate) fn current_position(accuracy: LocationAccuracy, timeout: Duration) -> Reply<Position> {
    if !available() {
        return Reply::err(ServiceError::Unsupported);
    }
    let (completer, reply) = reply();
    let options = options(accuracy, timeout.as_millis() as f64, 0.0);
    locate(&options, move |answer| {
        completer.complete(answer.map(|fix| position(&fix)).map_err(|e| failure(&e)))
    });
    reply
}

/// The browser keeps no fix to read without taking one.
pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    Reply::ready(Ok(None))
}

/// A watch's callbacks: its fixes' and its errors'.
type Callbacks = (Closure<dyn FnMut(JsValue)>, Closure<dyn FnMut(JsValue)>);

thread_local! {
    /// Each watch's callbacks, kept alive until it is cleared.
    static WATCHES: RefCell<HashMap<i32, Callbacks>> = RefCell::new(HashMap::new());
}

pub(crate) fn watch(settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    let fixes = sink.clone();
    let success = Closure::<dyn FnMut(JsValue)>::new(move |fix: JsValue| {
        fixes.position(position(&fix));
    });
    let errors = sink.clone();
    let error = Closure::<dyn FnMut(JsValue)>::new(move |error: JsValue| match failure(&error) {
        ServiceError::Denied => errors.end(ServiceError::Denied),
        // A watch waits for the next fix through one that took too long.
        ServiceError::TimedOut => {}
        other => errors.error(other),
    });
    let options = options(settings.accuracy, f64::INFINITY, 0.0);
    let started = GEOLOCATION.with(|geolocation| {
        geolocation.as_ref().map(|geolocation| {
            geolocation.watch_position(
                success.as_ref().unchecked_ref(),
                error.as_ref().unchecked_ref(),
                &options,
            )
        })
    });
    let id = match started {
        Some(Ok(id)) => {
            WATCHES.with(|watches| watches.borrow_mut().insert(id, (success, error)));
            Some(id)
        }
        Some(Err(_)) => {
            sink.end(ServiceError::Failed("the watch could not start".into()));
            None
        }
        None => {
            sink.end(ServiceError::Unsupported);
            None
        }
    };
    move || {
        let Some(id) = id else { return };
        // The page has one thread, which drops the watch.
        GEOLOCATION.with(|geolocation| {
            if let Some(geolocation) = geolocation {
                geolocation.clear_watch(id);
            }
        });
        WATCHES.with(|watches| watches.borrow_mut().remove(&id));
    }
}

/// A page opens no browser settings.
pub(crate) fn open_settings(_settings: Settings) -> ServiceResult<()> {
    Err(ServiceError::Unsupported)
}
