//! The handle an app reads the location through.

use std::fmt;

use viso_common::{PermissionState, Reply, ServiceResult};

use crate::mock::Mock;
use crate::watch::{self, Watch};
use crate::{LocationAccuracy, LocationSettings, POSITION_TIMEOUT, Position, os};

/// Reads the device's location and asks the user's leave to.
///
/// The system's geolocator holds nothing: make one wherever it is needed.
/// Its replies and watches may be awaited anywhere, or taken without an
/// executor through [`Reply::try_take`] and [`Watch::try_next`].
pub struct Geolocator {
    backend: Backend,
}

enum Backend {
    System,
    Mock(Mock),
}

impl Default for Geolocator {
    fn default() -> Self {
        Self::new()
    }
}

impl Geolocator {
    /// The system's location service.
    pub fn new() -> Self {
        Self {
            backend: Backend::System,
        }
    }

    /// A geolocator that reads no device and answers from `mock`'s script,
    /// for testing what an app does with the location.
    pub fn mock(mock: &Mock) -> Self {
        Self {
            backend: Backend::Mock(mock.clone()),
        }
    }

    /// Where the permission stands, without asking the user. A system that
    /// never asks answers [`PermissionState::Granted`].
    pub fn permission(&self) -> Reply<PermissionState> {
        match &self.backend {
            Backend::System => os::permission(),
            Backend::Mock(mock) => mock.permission(),
        }
    }

    /// Ask the user for the location while the app is in use, if the
    /// permission is undecided, and answer where it stands after; a decided
    /// permission answers at once, asking no one.
    pub fn request_permission(&self) -> Reply<PermissionState> {
        match &self.backend {
            Backend::System => os::request_permission(),
            Backend::Mock(mock) => mock.request_permission(),
        }
    }

    /// Whether the device's location services are on.
    pub fn service_enabled(&self) -> Reply<bool> {
        match &self.backend {
            Backend::System => os::service_enabled(),
            Backend::Mock(mock) => mock.service_enabled(),
        }
    }

    /// One fresh fix, as fine as `accuracy` asks: [`ServiceError::Denied`]
    /// without the permission, [`ServiceError::Disabled`] while the
    /// location services are off, [`ServiceError::TimedOut`] when none
    /// came in [`POSITION_TIMEOUT`].
    ///
    /// [`ServiceError::Denied`]: viso_common::ServiceError::Denied
    /// [`ServiceError::Disabled`]: viso_common::ServiceError::Disabled
    /// [`ServiceError::TimedOut`]: viso_common::ServiceError::TimedOut
    pub fn current_position(&self, accuracy: LocationAccuracy) -> Reply<Position> {
        match &self.backend {
            Backend::System => os::current_position(accuracy, POSITION_TIMEOUT),
            Backend::Mock(mock) => mock.current_position(accuracy),
        }
    }

    /// The last fix the system kept, taking no new one: `None` where it
    /// kept none, or keeps none at all (Windows, Linux, the web).
    pub fn last_known_position(&self) -> Reply<Option<Position>> {
        match &self.backend {
            Backend::System => os::last_known_position(),
            Backend::Mock(mock) => mock.last_known_position(),
        }
    }

    /// Follow the device as `settings` ask, from now until the [`Watch`] is
    /// dropped. Without the permission the watch reports
    /// [`ServiceError::Denied`] and ends.
    ///
    /// [`ServiceError::Denied`]: viso_common::ServiceError::Denied
    pub fn watch_position(&self, settings: LocationSettings) -> Watch {
        let (sink, watch) = watch::watch(&settings);
        match &self.backend {
            Backend::System => {
                let stop = os::watch(settings, sink);
                watch.on_drop(stop)
            }
            Backend::Mock(mock) => {
                mock.watch(settings, sink);
                watch
            }
        }
    }

    /// Open the system's settings of the app's location permission, where
    /// the user turns a refusal around; [`ServiceError::Unsupported`]
    /// where there are none to open.
    ///
    /// [`ServiceError::Unsupported`]: viso_common::ServiceError::Unsupported
    pub fn open_app_settings(&self) -> ServiceResult<()> {
        match &self.backend {
            Backend::System => os::open_settings(os::Settings::App),
            Backend::Mock(mock) => mock.open_settings(os::Settings::App),
        }
    }

    /// Open the system's location settings, where the user turns the
    /// location services on; [`ServiceError::Unsupported`] where there are
    /// none to open.
    ///
    /// [`ServiceError::Unsupported`]: viso_common::ServiceError::Unsupported
    pub fn open_location_settings(&self) -> ServiceResult<()> {
        match &self.backend {
            Backend::System => os::open_settings(os::Settings::Location),
            Backend::Mock(mock) => mock.open_settings(os::Settings::Location),
        }
    }
}

impl fmt::Debug for Geolocator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let backend = match self.backend {
            Backend::System => "system",
            Backend::Mock(_) => "mock",
        };
        f.debug_struct("Geolocator")
            .field("backend", &backend)
            .finish()
    }
}
