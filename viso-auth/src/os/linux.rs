//! Linux and the BSDs: the fingerprint reader through fprintd
//! (`net.reactivated.Fprint`) on the system bus.
//!
//! fprintd shows nothing: the device is claimed for the user, a
//! verification started, and its `VerifyStatus` signals followed until one
//! is final. Each request runs on a thread of its own, which ends with it.
//! There is no password fallback.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use event_listener::Event;
use futures_lite::StreamExt;
use viso_common::{Reply, ServiceError, ServiceResult, reply};
use zbus::zvariant::OwnedObjectPath;
use zbus::{Connection, Proxy};

use crate::{Availability, BiometricState, Biometry, Prompt};

const FPRINT: &str = "net.reactivated.Fprint";
const MANAGER: &str = "net.reactivated.Fprint.Manager";
const MANAGER_PATH: &str = "/net/reactivated/Fprint/Manager";
const DEVICE: &str = "net.reactivated.Fprint.Device";
/// The user fprintd verifies: the caller's.
const SELF: &str = "";

/// What a running verification is told to stop by.
#[derive(Default)]
struct Stop {
    stopped: AtomicBool,
    event: Event,
}

impl Stop {
    fn stop(&self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.event.notify(usize::MAX);
    }

    /// Resolves once stopped.
    async fn wait(&self) {
        loop {
            let listener = self.event.listen();
            if self.stopped.load(Ordering::SeqCst) {
                return;
            }
            listener.await;
        }
    }
}

pub(crate) struct System {
    /// The verification running, to stop it.
    showing: RefCell<Option<Arc<Stop>>>,
}

impl System {
    pub(crate) fn new() -> Self {
        Self {
            showing: RefCell::new(None),
        }
    }

    pub(crate) fn availability(&self) -> Reply<Availability> {
        run(|| zbus::block_on(availability()))
    }

    pub(crate) fn authenticate(&self, _prompt: &Prompt) -> Reply<()> {
        self.cancel();
        let stop = Arc::new(Stop::default());
        *self.showing.borrow_mut() = Some(stop.clone());
        run(move || zbus::block_on(verify(&stop)))
    }

    pub(crate) fn cancel(&self) {
        if let Some(stop) = self.showing.borrow_mut().take() {
            stop.stop();
        }
    }
}

/// Run `job` on a thread of its own, answering with what it returns.
fn run<T: Send + 'static>(job: impl FnOnce() -> ServiceResult<T> + Send + 'static) -> Reply<T> {
    let (completer, reply) = reply();
    let spawned = std::thread::Builder::new()
        .name("viso-auth".into())
        .spawn(move || completer.complete(job()));
    match spawned {
        Ok(_) => reply,
        // The completer went with the closure: the reply answers
        // `Cancelled`, but the reason is that no thread could start.
        Err(error) => Reply::err(ServiceError::Failed(error.to_string())),
    }
}

async fn availability() -> ServiceResult<Availability> {
    let Ok(device) = device().await else {
        return Ok(Availability::none());
    };
    let fingers: Result<Vec<String>, _> = device.call("ListEnrolledFingers", &(SELF,)).await;
    let biometrics = match fingers {
        Ok(fingers) if !fingers.is_empty() => BiometricState::Ready,
        Ok(_) => BiometricState::NotEnrolled,
        Err(error) => match failure(error) {
            ServiceError::Denied => BiometricState::Disabled,
            _ => BiometricState::NotEnrolled,
        },
    };
    Ok(Availability {
        biometrics,
        kinds: vec![Biometry::Fingerprint],
        passcode: false,
    })
}

/// The default fingerprint reader, or `Unsupported` without fprintd or a
/// reader.
async fn device() -> ServiceResult<Proxy<'static>> {
    let connection = Connection::system()
        .await
        .map_err(|_| ServiceError::Unsupported)?;
    let manager = Proxy::new(&connection, FPRINT, MANAGER_PATH, MANAGER)
        .await
        .map_err(failure)?;
    let path: OwnedObjectPath = manager
        .call("GetDefaultDevice", &())
        .await
        .map_err(failure)?;
    Proxy::new(&connection, FPRINT, path, DEVICE)
        .await
        .map_err(failure)
}

async fn verify(stop: &Stop) -> ServiceResult<()> {
    let device = device().await?;
    let () = device.call("Claim", &(SELF,)).await.map_err(failure)?;
    let result = verify_claimed(&device, stop).await;
    // The reader is the user's again whatever happened.
    let _: Result<(), _> = device.call("VerifyStop", &()).await;
    let _: Result<(), _> = device.call("Release", &()).await;
    result
}

async fn verify_claimed(device: &Proxy<'_>, stop: &Stop) -> ServiceResult<()> {
    let mut statuses = device
        .receive_signal("VerifyStatus")
        .await
        .map_err(failure)?;
    let () = device
        .call("VerifyStart", &("any",))
        .await
        .map_err(failure)?;
    loop {
        let next = futures_lite::future::or(async { Some(statuses.next().await) }, async {
            stop.wait().await;
            None
        })
        .await;
        let message = match next {
            None => return Err(ServiceError::Cancelled),
            Some(None) => return Err(ServiceError::Failed("fprintd went away".into())),
            Some(Some(message)) => message,
        };
        let (status, done): (String, bool) = message.body().deserialize().map_err(failure)?;
        match status.as_str() {
            "verify-match" => return Ok(()),
            "verify-no-match" if done => return Err(ServiceError::Denied),
            "verify-disconnected" => return Err(ServiceError::Unsupported),
            // Retry prompts: the finger was too quick, off centre and so on.
            _ if !done => {}
            _ => return Err(ServiceError::Failed(status)),
        }
    }
}

/// A D-Bus error as a service error.
fn failure(error: impl Into<zbus::Error>) -> ServiceError {
    match error.into() {
        zbus::Error::MethodError(name, message, _) => match name.as_str() {
            "net.reactivated.Fprint.Error.PermissionDenied" => ServiceError::Denied,
            "net.reactivated.Fprint.Error.NoSuchDevice"
            | "net.reactivated.Fprint.Error.NoEnrolledPrints"
            | "org.freedesktop.DBus.Error.ServiceUnknown" => ServiceError::Unsupported,
            "net.reactivated.Fprint.Error.AlreadyInUse" => {
                ServiceError::Failed("the fingerprint reader is in use".into())
            }
            _ => ServiceError::Failed(message.unwrap_or_else(|| name.to_string())),
        },
        error => ServiceError::Failed(error.to_string()),
    }
}
