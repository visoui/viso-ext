//! Linux and the BSDs: the desktop's `org.freedesktop.Notifications`
//! server on the session bus. The server numbers notifications itself; a
//! worker thread owns the connection and keeps the number each id was
//! given, to replace and to withdraw by it. The desktop never gates
//! notifications, so the permission stands granted.
//!
//! The server tells what the user did by signal: a listener thread hears
//! `ActionInvoked` and `NotificationClosed` and hands them to the worker,
//! which knows the ids they stand for, in the order they came after the
//! notifications they answer. Every notification carries the server's
//! `default` action, which clicking it invokes, and the app's actions
//! under keys of the crate's, so an app's action named `default` stays its
//! own. An action closes the notification on most servers; that closing is
//! not told as a dismissal.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc;

use viso_common::{Reply, ServiceError, ServiceResult, reply};
use zbus::blocking::{Connection, MessageIterator};
use zbus::zvariant::Value;

use crate::feed::SYSTEM;
use crate::{Notification, PermissionState, Response};

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";

/// How long the server keeps a notification up: its own default.
const DEFAULT_TIMEOUT: i32 = -1;

/// The action the server invokes when the notification itself is clicked.
const DEFAULT_ACTION: &str = "default";
/// What the keys of the app's actions start with.
const ACTION_KEY: &str = "app.";

/// The urgency hint's `critical`.
const CRITICAL: u8 = 2;

/// `NotificationClosed`'s reason for a notification closed by
/// `CloseNotification`: the app's own withdrawal.
const CLOSED_BY_CALL: u32 = 3;

/// The notifications showing, by the server's number for each id.
#[derive(Default)]
struct Shown {
    numbers: HashMap<String, u32>,
    /// Those the user acted on, whose closing is not a dismissal.
    acted: HashSet<u32>,
}

impl Shown {
    fn clear(&mut self) {
        self.numbers.clear();
        self.acted.clear();
    }

    fn id(&self, number: u32) -> Option<&String> {
        self.numbers
            .iter()
            .find_map(|(id, n)| (*n == number).then_some(id))
    }
}

type Job = Box<dyn FnOnce(ServiceResult<&Connection>, &mut Shown) + Send>;

/// What the worker is handed.
enum Work {
    Job(Job),
    /// What the server told, by signal.
    Signal(Signal),
    /// The notifier is gone: close the connection and end.
    Stop,
}

enum Signal {
    /// `ActionInvoked`: the notification's number, and the action's key.
    Invoked(u32, String),
    /// `NotificationClosed`: the notification's number, and the reason.
    Closed(u32, u32),
}

pub(crate) struct System {
    app: String,
    /// The worker's queue, which starts it.
    jobs: std::cell::OnceCell<mpsc::Sender<Work>>,
}

impl System {
    pub(crate) fn new(app: &str) -> Self {
        Self {
            app: app.to_owned(),
            jobs: std::cell::OnceCell::new(),
        }
    }

    pub(crate) fn notify(&self, notification: Notification) -> Reply<()> {
        let app = self.app.clone();
        let (completer, reply) = reply();
        self.run(move |connection, shown| {
            completer.complete(connection.and_then(|c| show(c, shown, &app, notification)));
        });
        reply
    }

    pub(crate) fn withdraw(&self, id: &str) {
        let id = id.to_owned();
        self.run(move |connection, shown| {
            let (Ok(connection), Some(number)) = (connection, shown.numbers.remove(&id)) else {
                return;
            };
            shown.acted.remove(&number);
            // A notification the user already closed is gone either way.
            let _ = connection.call_method(
                Some(SERVER),
                SERVER_PATH,
                Some(SERVER),
                "CloseNotification",
                &number,
            );
        });
    }

    pub(crate) fn permission(&self) -> Reply<PermissionState> {
        super::ungated()
    }

    pub(crate) fn request_permission(&self) -> Reply<PermissionState> {
        super::ungated()
    }

    /// Queue `job` on the worker, which is told when there is no session
    /// bus.
    fn run(&self, job: impl FnOnce(ServiceResult<&Connection>, &mut Shown) + Send + 'static) {
        let jobs = self.jobs.get_or_init(spawn);
        if let Err(mpsc::SendError(Work::Job(job))) = jobs.send(Work::Job(Box::new(job))) {
            // The thread could not start.
            job(Err(ServiceError::Unsupported), &mut Shown::default());
        }
    }
}

impl Drop for System {
    fn drop(&mut self) {
        if let Some(jobs) = self.jobs.get() {
            let _ = jobs.send(Work::Stop);
        }
    }
}

fn spawn() -> mpsc::Sender<Work> {
    let (jobs, queue) = mpsc::channel::<Work>();
    let signals = jobs.clone();
    let _ = std::thread::Builder::new()
        .name("viso-local-notification".into())
        .spawn(move || serve(&queue, &signals));
    jobs
}

/// Run the jobs in the order queued, connecting on the first and again
/// after a connection could not be made, and tell what the server signals.
fn serve(queue: &mpsc::Receiver<Work>, signals: &mpsc::Sender<Work>) {
    let mut connection: Option<Connection> = None;
    let mut shown = Shown::default();
    for work in queue {
        match work {
            Work::Job(job) => {
                if connection.is_none() {
                    connection = Connection::session().ok();
                    shown.clear();
                    if let Some(connection) = &connection {
                        listen(connection, signals.clone());
                    }
                }
                match &connection {
                    Some(connection) => job(Ok(connection), &mut shown),
                    None => job(Err(ServiceError::Unsupported), &mut shown),
                }
            }
            Work::Signal(signal) => {
                if let Some(response) = respond(&mut shown, signal) {
                    SYSTEM.deliver(response);
                }
            }
            Work::Stop => break,
        }
    }
    // Closing ends the listener's stream, and with it its thread.
    if let Some(connection) = connection {
        let _ = connection.close();
    }
}

/// Hear the server's signals on a thread of their own, handing each to the
/// worker.
fn listen(connection: &Connection, worker: mpsc::Sender<Work>) {
    let rule = zbus::MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(SERVER)
        .and_then(|rule| rule.path(SERVER_PATH))
        .map(|rule| rule.build());
    let Ok(messages) =
        rule.and_then(|rule| MessageIterator::for_match_rule(rule, connection, None))
    else {
        // Notifications still show, with no responses.
        return;
    };
    let _ = std::thread::Builder::new()
        .name("viso-local-notification signals".into())
        .spawn(move || {
            for message in messages {
                let Ok(message) = message else { break };
                let body = message.body();
                let signal = match message.header().member().map(|m| m.as_str()) {
                    Some("ActionInvoked") => body
                        .deserialize::<(u32, String)>()
                        .ok()
                        .map(|(number, key)| Signal::Invoked(number, key)),
                    Some("NotificationClosed") => body
                        .deserialize::<(u32, u32)>()
                        .ok()
                        .map(|(number, reason)| Signal::Closed(number, reason)),
                    _ => None,
                };
                if let Some(signal) = signal
                    && worker.send(Work::Signal(signal)).is_err()
                {
                    break;
                }
            }
        });
}

/// The response a signal stands for, if it is about a notification shown
/// here and the user's doing.
fn respond(shown: &mut Shown, signal: Signal) -> Option<Response> {
    match signal {
        Signal::Invoked(number, key) => {
            let id = shown.id(number)?.clone();
            let response = if key == DEFAULT_ACTION {
                Response::Opened { id }
            } else {
                Response::Action {
                    id,
                    action: key.strip_prefix(ACTION_KEY)?.to_owned(),
                }
            };
            shown.acted.insert(number);
            Some(response)
        }
        Signal::Closed(number, reason) => {
            let acted = shown.acted.remove(&number);
            let id = shown.id(number)?.clone();
            shown.numbers.remove(&id);
            (!acted && reason != CLOSED_BY_CALL).then_some(Response::Dismissed { id })
        }
    }
}

fn show(
    connection: &Connection,
    shown: &mut Shown,
    app: &str,
    notification: Notification,
) -> ServiceResult<()> {
    let replaces = shown.numbers.get(&notification.id).copied().unwrap_or(0);
    let mut actions = vec![DEFAULT_ACTION.to_owned(), String::new()];
    for action in &notification.actions {
        actions.push(format!("{ACTION_KEY}{}", action.id));
        actions.push(action.title.clone());
    }
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    if notification.urgent {
        hints.insert("urgency", Value::U8(CRITICAL));
    }
    let number: u32 = connection
        .call_method(
            Some(SERVER),
            SERVER_PATH,
            Some(SERVER),
            "Notify",
            &(
                app,
                replaces,
                "",
                notification.title.as_str(),
                notification.body.as_str(),
                &actions[..],
                hints,
                DEFAULT_TIMEOUT,
            ),
        )
        .map_err(failure)?
        .body()
        .deserialize()
        .map_err(failure)?;
    // Shown afresh, a replaced notification may be acted on again.
    shown.acted.remove(&number);
    shown.numbers.insert(notification.id, number);
    Ok(())
}

/// A D-Bus failure as a service error: no notification server running
/// means there are no notifications here.
fn failure(error: zbus::Error) -> ServiceError {
    const MISSING: [&str; 4] = [
        "org.freedesktop.DBus.Error.ServiceUnknown",
        "org.freedesktop.DBus.Error.UnknownInterface",
        "org.freedesktop.DBus.Error.UnknownMethod",
        "org.freedesktop.DBus.Error.UnknownObject",
    ];
    match &error {
        zbus::Error::MethodError(name, ..) if MISSING.contains(&name.as_str()) => {
            ServiceError::Unsupported
        }
        _ => ServiceError::Failed(error.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(id: &str, number: u32) -> Shown {
        let mut shown = Shown::default();
        shown.numbers.insert(id.into(), number);
        shown
    }

    #[test]
    fn signals_become_responses_to_the_ids_shown() {
        let mut state = shown("call", 7);
        let invoked = |key: &str| Signal::Invoked(7, key.into());
        assert_eq!(
            respond(&mut state, invoked("app.answer")),
            Some(Response::Action {
                id: "call".into(),
                action: "answer".into()
            })
        );
        // The server closes it after the action: no dismissal.
        assert_eq!(respond(&mut state, Signal::Closed(7, 2)), None);
        assert!(state.numbers.is_empty());
        // Another app's notification, or a key not the crate's, tells
        // nothing.
        let mut state = shown("note", 8);
        assert_eq!(
            respond(&mut state, Signal::Invoked(9, "default".into())),
            None
        );
        assert_eq!(
            respond(&mut state, Signal::Invoked(8, "answer".into())),
            None
        );
        assert_eq!(
            respond(&mut state, Signal::Invoked(8, "default".into())),
            Some(Response::Opened { id: "note".into() })
        );
    }

    #[test]
    fn a_close_is_a_dismissal_unless_the_app_withdrew_it() {
        let mut state = shown("note", 3);
        assert_eq!(
            respond(&mut state, Signal::Closed(3, 1)),
            Some(Response::Dismissed { id: "note".into() })
        );
        assert_eq!(respond(&mut state, Signal::Closed(3, 2)), None);
        let mut state = shown("note", 4);
        assert_eq!(respond(&mut state, Signal::Closed(4, CLOSED_BY_CALL)), None);
        assert!(state.numbers.is_empty());
    }
}
