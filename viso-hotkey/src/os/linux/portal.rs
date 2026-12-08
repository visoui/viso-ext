//! Wayland: the desktop portal's global shortcuts. Each hotkey has a
//! session of its own, which binds its one shortcut with the key as the
//! preferred trigger: the desktop may ask the user, who may pick another
//! key or none. Unregistering closes the session. Presses come as the
//! portal's `Activated` signals, which a thread reads.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use viso_common::Completer;
use zbus::blocking::{Connection, MessageIterator};
use zbus::message::Type;
use zbus::zvariant::{DynamicType, ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Error, MatchRule};

use crate::feed::SYSTEM;
use crate::{Hotkey, HotkeyError, HotkeyId};

const DESKTOP: &str = "org.freedesktop.portal.Desktop";
const DESKTOP_PATH: &str = "/org/freedesktop/portal/desktop";
const SHORTCUTS: &str = "org.freedesktop.portal.GlobalShortcuts";
const REQUEST: &str = "org.freedesktop.portal.Request";
const SESSION: &str = "org.freedesktop.portal.Session";

struct Portal {
    connection: Connection,
    /// The hotkey of each open session, by the session's path.
    sessions: Mutex<HashMap<String, HotkeyId>>,
}

static PORTAL: OnceLock<Option<Portal>> = OnceLock::new();

fn portal() -> Option<&'static Portal> {
    PORTAL
        .get_or_init(|| {
            let connection = Connection::session().ok()?;
            let listening = connection.clone();
            std::thread::Builder::new()
                .name("viso-hotkey".into())
                .spawn(move || listen(&listening))
                .ok()?;
            Some(Portal {
                connection,
                sessions: Mutex::new(HashMap::new()),
            })
        })
        .as_ref()
}

impl Portal {
    fn sessions(&self) -> MutexGuard<'_, HashMap<String, HotkeyId>> {
        self.sessions.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Read the `Activated` signals: a press of a session's shortcut.
fn listen(connection: &Connection) {
    let Ok(rule) = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(SHORTCUTS)
        .and_then(|b| b.member("Activated"))
        .map(|b| b.build())
    else {
        return;
    };
    let Ok(signals) = MessageIterator::for_match_rule(rule, connection, None) else {
        return;
    };
    for message in signals.flatten() {
        let Ok((session, _id, _time, _options)) =
            message
                .body()
                .deserialize::<(OwnedObjectPath, String, u64, HashMap<String, OwnedValue>)>()
        else {
            continue;
        };
        let id = PORTAL
            .get()
            .and_then(Option::as_ref)
            .and_then(|p| p.sessions().get(session.as_str()).copied());
        if let Some(id) = id {
            SYSTEM.deliver(id);
        }
    }
}

pub(super) fn register(
    id: HotkeyId,
    hotkey: Hotkey,
    description: String,
    done: Completer<Result<(), HotkeyError>>,
) {
    // The desktop may wait on the user: on a thread of its own.
    let spawned = std::thread::Builder::new()
        .name("viso-hotkey-bind".into())
        .spawn(move || done.complete(Ok(bind(id, &hotkey, &description))));
    // On failure the closure, and the completer in it, is dropped.
    drop(spawned);
}

fn bind(id: HotkeyId, hotkey: &Hotkey, description: &str) -> Result<(), HotkeyError> {
    let portal = portal().ok_or(HotkeyError::Unsupported)?;
    let connection = &portal.connection;
    let trigger = super::trigger(hotkey).ok_or(HotkeyError::Invalid)?;
    let created = request(connection, DESKTOP_PATH, "CreateSession", |mut options| {
        options.insert("session_handle_token", Value::from(token()));
        (options,)
    })?;
    let session = created
        .get("session_handle")
        .and_then(|v| {
            String::try_from(v.try_clone().ok()?).ok().or_else(|| {
                OwnedObjectPath::try_from(v.try_clone().ok()?)
                    .ok()
                    .map(|p| p.to_string())
            })
        })
        .ok_or_else(|| HotkeyError::Failed("the portal made no session".into()))?;
    let path =
        ObjectPath::try_from(session.as_str()).map_err(|e| HotkeyError::Failed(e.to_string()))?;
    portal.sessions().insert(session.clone(), id);
    let name = format!("viso-{}", id.0);
    let mut shortcut: HashMap<&str, Value<'_>> = HashMap::new();
    shortcut.insert("description", Value::from(description));
    shortcut.insert("preferred_trigger", Value::from(trigger.as_str()));
    let bound = request(connection, DESKTOP_PATH, "BindShortcuts", |options| {
        (path.clone(), vec![(name.as_str(), shortcut)], "", options)
    })
    .and_then(|results| {
        let shortcuts: Vec<(String, HashMap<String, OwnedValue>)> = results
            .get("shortcuts")
            .and_then(|v| v.try_clone().ok())
            .and_then(|v| v.try_into().ok())
            .unwrap_or_default();
        if shortcuts.iter().any(|(bound, _)| *bound == name) {
            Ok(())
        } else {
            Err(HotkeyError::Declined)
        }
    });
    if bound.is_err() {
        close(portal, &session);
    }
    bound
}

pub(super) fn unregister(id: HotkeyId) {
    let Some(portal) = PORTAL.get().and_then(Option::as_ref) else {
        return;
    };
    let session = portal
        .sessions()
        .iter()
        .find(|(_, held)| **held == id)
        .map(|(path, _)| path.clone());
    if let Some(session) = session {
        close(portal, &session);
    }
}

fn close(portal: &Portal, session: &str) {
    portal.sessions().remove(session);
    let _ = portal
        .connection
        .call_method(Some(DESKTOP), session, Some(SESSION), "Close", &());
}

/// A token naming a request or session, unique in the process.
fn token() -> String {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    format!(
        "viso_{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

/// Call `method` of the global shortcuts with the body `body` makes from
/// the request's options, and wait for its `Response`: the results when it
/// succeeded, `Declined` when the user dismissed it.
fn request<B>(
    connection: &Connection,
    path: &str,
    method: &str,
    body: impl FnOnce(HashMap<&'static str, Value<'static>>) -> B,
) -> Result<HashMap<String, OwnedValue>, HotkeyError>
where
    B: zbus::export::serde::Serialize + DynamicType,
{
    let token = token();
    let sender = connection
        .unique_name()
        .ok_or_else(|| HotkeyError::Failed("the bus connection has no name".into()))?
        .trim_start_matches(':')
        .replace('.', "_");
    // Subscribing before the call means its answer cannot be missed.
    let expected = format!("{DESKTOP_PATH}/request/{sender}/{token}");
    let mut responses = responses(connection, &expected)?;
    let mut options = HashMap::new();
    options.insert("handle_token", Value::from(token));
    let handle: OwnedObjectPath = connection
        .call_method(Some(DESKTOP), path, Some(SHORTCUTS), method, &body(options))
        .map_err(failure)?
        .body()
        .deserialize()
        .map_err(failure)?;
    if handle.as_str() != expected {
        responses = self::responses(connection, handle.as_str())?;
    }
    let message = responses
        .next()
        .ok_or(HotkeyError::Declined)?
        .map_err(failure)?;
    let (code, results): (u32, HashMap<String, OwnedValue>) =
        message.body().deserialize().map_err(failure)?;
    match code {
        0 => Ok(results),
        1 => Err(HotkeyError::Declined),
        _ => Err(HotkeyError::Failed("the portal ended the request".into())),
    }
}

fn responses(connection: &Connection, path: &str) -> Result<MessageIterator, HotkeyError> {
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(REQUEST)
        .and_then(|b| b.member("Response"))
        .and_then(|b| b.path(path))
        .map_err(failure)?
        .build();
    MessageIterator::for_match_rule(rule, connection, None).map_err(failure)
}

/// A D-Bus failure: a portal that is not running, or lacks the global
/// shortcuts, means there are none here.
fn failure(error: Error) -> HotkeyError {
    const MISSING: [&str; 4] = [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
    ];
    match &error {
        Error::MethodError(name, ..) if MISSING.contains(&name.as_str()) => {
            HotkeyError::Unsupported
        }
        _ => HotkeyError::Failed(error.to_string()),
    }
}
