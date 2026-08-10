//! Linux: GeoClue2 on the system bus. Each fix and each watch runs on a
//! thread of its own: it asks the manager for a client, names the app and
//! the accuracy wanted, starts it, and reads each `LocationUpdated` signal's
//! new location. A thread waits on the bus and on its own end together, so
//! a timed-out fix or a dropped watch stops its client at once.
//!
//! GeoClue's agent decides whether an app may locate; there is no leave to
//! ask the user for beforehand, so the permission stands granted where the
//! service answers, and a client the agent refuses answers
//! [`ServiceError::Denied`]. Without GeoClue every call answers
//! [`ServiceError::Unsupported`]. In a Flatpak sandbox, which reaches no
//! system bus, the location portal would be the way; this crate does not
//! take it.

use std::future::Future;
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};
use std::time::{Duration, Instant, SystemTime};

use futures_core::Stream;
use viso_common::{Completer, PermissionState, Reply, ServiceError, ServiceResult, reply};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

use super::Settings;
use crate::watch::Sink;
use crate::{LocationAccuracy, LocationSettings, Position};

const SERVICE: &str = "org.freedesktop.GeoClue2";
const MANAGER_PATH: &str = "/org/freedesktop/GeoClue2/Manager";
const MANAGER: &str = "org.freedesktop.GeoClue2.Manager";
const CLIENT: &str = "org.freedesktop.GeoClue2.Client";
const LOCATION: &str = "org.freedesktop.GeoClue2.Location";

/// The GeoClue accuracy level nearest `accuracy`.
fn level(accuracy: LocationAccuracy) -> u32 {
    match accuracy {
        LocationAccuracy::Lowest => 1,
        LocationAccuracy::Low => 4,
        LocationAccuracy::Medium => 5,
        LocationAccuracy::High => 6,
        LocationAccuracy::Best | LocationAccuracy::BestForNavigation => 8,
    }
}

/// What a bus error stands for.
fn failure(error: zbus::Error) -> ServiceError {
    match &error {
        zbus::Error::MethodError(name, _, _) => match name.as_str() {
            "org.freedesktop.DBus.Error.AccessDenied" => ServiceError::Denied,
            "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.NameHasNoOwner" => ServiceError::Unsupported,
            _ => ServiceError::Failed(error.to_string()),
        },
        zbus::Error::FDO(fdo) => match **fdo {
            zbus::fdo::Error::AccessDenied(_) => ServiceError::Denied,
            zbus::fdo::Error::ServiceUnknown(_) | zbus::fdo::Error::NameHasNoOwner(_) => {
                ServiceError::Unsupported
            }
            _ => ServiceError::Failed(error.to_string()),
        },
        // No system bus to reach.
        zbus::Error::InputOutput(_) | zbus::Error::Address(_) => ServiceError::Unsupported,
        _ => ServiceError::Failed(error.to_string()),
    }
}

/// The name GeoClue's agent knows the app by: its executable's.
fn desktop_id() -> String {
    std::env::current_exe()
        .ok()
        .and_then(|path| {
            path.file_stem()
                .map(|stem| stem.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "viso-app".into())
}

/// Wakes the thread a future runs on.
struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Run `future` on this thread until it is done, `stop` is set or
/// `deadline` passes; `None` in the last two cases.
fn run<F: Future>(future: F, stop: &AtomicBool, deadline: Option<Instant>) -> Option<F::Output> {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if stop.load(Ordering::Acquire) {
            return None;
        }
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return Some(output);
        }
        match deadline {
            Some(deadline) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return None;
                }
                thread::park_timeout(left);
            }
            None => thread::park(),
        }
    }
}

/// A started client of GeoClue's, stopped when dropped.
struct Client {
    connection: Connection,
    client: Proxy<'static>,
}

impl Client {
    async fn start(accuracy: LocationAccuracy, distance: f64) -> zbus::Result<Client> {
        let connection = Connection::system().await?;
        let manager = Proxy::new(&connection, SERVICE, MANAGER_PATH, MANAGER).await?;
        let path: OwnedObjectPath = manager.call("GetClient", &()).await?;
        let client = Proxy::new_owned(connection.clone(), SERVICE, path, CLIENT).await?;
        client.set_property("DesktopId", desktop_id()).await?;
        client
            .set_property("RequestedAccuracyLevel", level(accuracy))
            .await?;
        if distance > 0.0 {
            client
                .set_property("DistanceThreshold", distance.round() as u32)
                .await?;
        }
        Ok(Client { connection, client })
    }

    /// The fixes from now on, the one GeoClue holds first.
    async fn fixes(&self) -> zbus::Result<(Option<Position>, zbus::proxy::SignalStream<'static>)> {
        let updates = self.client.receive_signal("LocationUpdated").await?;
        self.client.call::<_, _, ()>("Start", &()).await?;
        let held: OwnedObjectPath = self.client.get_property("Location").await?;
        let first = if held.as_str() == "/" {
            None
        } else {
            Some(read(&self.connection, held).await?)
        };
        Ok((first, updates))
    }

    /// The next fix the client reports.
    async fn next(
        &self,
        updates: &mut zbus::proxy::SignalStream<'static>,
    ) -> zbus::Result<Option<Position>> {
        let Some(message) = std::future::poll_fn(|cx| Pin::new(&mut *updates).poll_next(cx)).await
        else {
            return Ok(None);
        };
        let (_old, new): (OwnedObjectPath, OwnedObjectPath) = message.body().deserialize()?;
        read(&self.connection, new).await.map(Some)
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let client = self.client.clone();
        // The bus may be gone; a client it lost is stopped with it.
        let _ = zbus::block_on(client.call::<_, _, ()>("Stop", &()));
    }
}

/// A Location object's fix; GeoClue marks what it does not know negative,
/// the altitude with the lowest double.
async fn read(connection: &Connection, path: OwnedObjectPath) -> zbus::Result<Position> {
    let location = Proxy::new(connection, SERVICE, path, LOCATION).await?;
    let mut position = Position::new(
        location.get_property("Latitude").await?,
        location.get_property("Longitude").await?,
    );
    position.accuracy = location.get_property::<f64>("Accuracy").await?.max(0.0);
    let altitude: f64 = location.get_property("Altitude").await?;
    position.altitude = (altitude > -1.0e300).then_some(altitude);
    let known = |value: f64| (value >= 0.0).then_some(value);
    position.speed = known(location.get_property("Speed").await?);
    position.heading = known(location.get_property("Heading").await?);
    if let Ok((seconds, micros)) = location.get_property::<(u64, u64)>("Timestamp").await
        && seconds > 0
    {
        position.timestamp =
            SystemTime::UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_micros(micros);
    }
    Ok(position)
}

/// Run `job` on a thread of its own, or answer `completer` that it could
/// not start.
fn spawn<T: Send + 'static>(
    completer: Completer<T>,
    job: impl FnOnce(Completer<T>) + Send + 'static,
) {
    let (sent, kept) = std::sync::mpsc::channel();
    let started = thread::Builder::new()
        .name("viso-geolocator".into())
        .spawn(move || {
            if let Ok(completer) = kept.recv() {
                job(completer);
            }
        });
    match started {
        Ok(_) => {
            let _ = sent.send(completer);
        }
        Err(error) => completer.complete(Err(ServiceError::Failed(error.to_string()))),
    }
}

/// Whether GeoClue answers on the system bus.
async fn reachable() -> zbus::Result<()> {
    let connection = Connection::system().await?;
    let manager = Proxy::new(&connection, SERVICE, MANAGER_PATH, MANAGER).await?;
    // Reading a property starts the service, which the bus activates.
    manager.get_property::<bool>("InUse").await.map(drop)
}

pub(crate) fn permission() -> Reply<PermissionState> {
    let (completer, reply) = reply();
    spawn(completer, |completer| {
        let reached = zbus::block_on(reachable());
        completer.complete(reached.map(|()| PermissionState::Granted).map_err(failure));
    });
    reply
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    permission()
}

pub(crate) fn service_enabled() -> Reply<bool> {
    let (completer, reply) = reply();
    spawn(completer, |completer| {
        completer.complete(match zbus::block_on(reachable()) {
            Ok(()) => Ok(true),
            Err(error) => match failure(error) {
                ServiceError::Unsupported => Ok(false),
                error => Err(error),
            },
        });
    });
    reply
}

pub(crate) fn current_position(accuracy: LocationAccuracy, timeout: Duration) -> Reply<Position> {
    let (completer, reply) = reply();
    spawn(completer, move |completer| {
        let never = AtomicBool::new(false);
        let fix = async {
            let client = Client::start(accuracy, 0.0).await?;
            let (first, mut updates) = client.fixes().await?;
            match first {
                Some(position) => Ok(position),
                None => client
                    .next(&mut updates)
                    .await?
                    .ok_or_else(|| zbus::Error::Failure("GeoClue stopped reporting".into())),
            }
        };
        completer.complete(match run(fix, &never, Some(Instant::now() + timeout)) {
            Some(fix) => fix.map_err(failure),
            None => Err(ServiceError::TimedOut),
        });
    });
    reply
}

/// GeoClue keeps no fix to read without starting a client.
pub(crate) fn last_known_position() -> Reply<Option<Position>> {
    Reply::ready(Ok(None))
}

/// Ends a watch's thread: sets its flag and wakes it.
struct Stop(Arc<AtomicBool>, Thread);

pub(crate) fn watch(settings: LocationSettings, sink: Sink) -> impl FnOnce() + Send + 'static {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let unstarted = sink.clone();
    let started = thread::Builder::new()
        .name("viso-geolocator watch".into())
        .spawn(move || {
            let follow = async {
                let client = Client::start(settings.accuracy, settings.distance_filter).await?;
                let (first, mut updates) = client.fixes().await?;
                if let Some(position) = first {
                    sink.position(position);
                }
                while sink.is_open() {
                    match client.next(&mut updates).await {
                        Ok(Some(position)) => sink.position(position),
                        Ok(None) => return Err(zbus::Error::Failure("GeoClue stopped".into())),
                        Err(error) => sink.error(failure(error)),
                    }
                }
                Ok(())
            };
            if let Some(Err(error)) = run(follow, &flag, None) {
                sink.end(failure(error));
            }
        });
    let stop = match started {
        Ok(handle) => Some(Stop(stop, handle.thread().clone())),
        Err(error) => {
            unstarted.end(ServiceError::Failed(error.to_string()));
            None
        }
    };
    move || {
        if let Some(Stop(flag, thread)) = stop {
            flag.store(true, Ordering::Release);
            thread.unpark();
        }
    }
}

/// The desktops share no location settings page.
pub(crate) fn open_settings(_settings: Settings) -> ServiceResult<()> {
    Err(ServiceError::Unsupported)
}
