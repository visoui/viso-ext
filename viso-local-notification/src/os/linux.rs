//! Linux and the BSDs: the desktop's `org.freedesktop.Notifications`
//! server on the session bus. The server numbers notifications itself; a
//! worker thread owns the connection and keeps the number each id was
//! given, to replace and to withdraw by it. The desktop never gates
//! notifications, so the permission stands granted.

use std::collections::HashMap;
use std::sync::mpsc;

use viso_common::{Reply, ServiceError, ServiceResult, reply};
use zbus::blocking::Connection;
use zbus::zvariant::Value;

use crate::{Notification, PermissionState};

const SERVER: &str = "org.freedesktop.Notifications";
const SERVER_PATH: &str = "/org/freedesktop/Notifications";

/// How long the server keeps a notification up: its own default.
const DEFAULT_TIMEOUT: i32 = -1;

/// The server's number for each id shown.
type Shown = HashMap<String, u32>;

type Job = Box<dyn FnOnce(ServiceResult<&Connection>, &mut Shown) + Send>;

pub(crate) struct System {
    app: String,
    /// The worker's queue, which starts it; the worker ends with it.
    jobs: std::cell::OnceCell<mpsc::Sender<Job>>,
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
            let (Ok(connection), Some(number)) = (connection, shown.remove(&id)) else {
                return;
            };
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
        if let Err(mpsc::SendError(job)) = jobs.send(Box::new(job)) {
            // The thread could not start.
            job(Err(ServiceError::Unsupported), &mut Shown::new());
        }
    }
}

fn spawn() -> mpsc::Sender<Job> {
    let (jobs, queue) = mpsc::channel::<Job>();
    let _ = std::thread::Builder::new()
        .name("viso-local-notification".into())
        .spawn(move || serve(&queue));
    jobs
}

/// Run the jobs in the order queued, connecting on the first and again
/// after a connection could not be made.
fn serve(queue: &mpsc::Receiver<Job>) {
    let mut connection: Option<Connection> = None;
    let mut shown = Shown::new();
    for job in queue {
        if connection.is_none() {
            connection = Connection::session().ok();
            shown.clear();
        }
        match &connection {
            Some(connection) => job(Ok(connection), &mut shown),
            None => job(Err(ServiceError::Unsupported), &mut shown),
        }
    }
}

fn show(
    connection: &Connection,
    shown: &mut Shown,
    app: &str,
    notification: Notification,
) -> ServiceResult<()> {
    let replaces = shown.get(&notification.id).copied().unwrap_or(0);
    let actions: [&str; 0] = [];
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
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
    shown.insert(notification.id, number);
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
