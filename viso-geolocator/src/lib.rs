//! The device's location for Viso apps, on each platform's own service:
//! one fix, a watch that follows the device, the last fix the system kept,
//! and the user's leave.
//!
//! ```no_run
//! use viso_geolocator::{Geolocator, LocationAccuracy, LocationSettings, PermissionState};
//!
//! # async fn follow() -> viso_geolocator::ServiceResult<()> {
//! let geolocator = Geolocator::new();
//! if geolocator.request_permission().await? != PermissionState::Granted {
//!     return Ok(());
//! }
//! let here = geolocator.current_position(LocationAccuracy::High).await?;
//! println!("{}, {} within {} m", here.latitude, here.longitude, here.accuracy);
//!
//! // Every move of 10 m or more, until the watch is dropped.
//! let mut watch = geolocator.watch_position(LocationSettings {
//!     accuracy: LocationAccuracy::BestForNavigation,
//!     distance_filter: 10.0,
//! });
//! while let Some(report) = watch.next().await {
//!     match report {
//!         Ok(position) => println!("moved to {}, {}", position.latitude, position.longitude),
//!         Err(error) => println!("no fix: {error}"),
//!     }
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Every asynchronous call returns a [`Reply`], a one-shot future that
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Reply::try_take`]. A [`Watch`] is taken the same way,
//! through [`Watch::next`] or [`Watch::try_next`]. The system answers from
//! its own thread; nothing waits on the caller's, so a UI thread may call
//! anything here. A call fails with a [`ServiceError`]: [`Unsupported`]
//! where there is no location service, [`Denied`] without the user's
//! leave, [`Disabled`] while the location services are off, [`TimedOut`]
//! when no fix came in [`POSITION_TIMEOUT`], [`Failed`] with the system's
//! reason otherwise.
//!
//! Reading the location needs the permission granted: ask with
//! [`Geolocator::request_permission`] first. A position asked for without
//! it answers [`Denied`], asking no one, except in a browser, which asks
//! itself. For tests without a device, [`Geolocator::mock`] answers from a
//! scripted [`Mock`] instead.
//!
//! # Platforms
//!
//! | Platform | Location through | Permission |
//! |---|---|---|
//! | macOS, iOS | `CLLocationManager`, on a thread of the crate's | when in use, asked |
//! | Android | `LocationManager` (no Play services), API 26+ | `ACCESS_FINE_LOCATION` and `ACCESS_COARSE_LOCATION`, asked |
//! | Windows | `Windows.Devices.Geolocation.Geolocator` | the location privacy setting, asked where Windows prompts |
//! | Linux | GeoClue2 on the system bus | the GeoClue agent's |
//! | Web | `navigator.geolocation` | the Permissions API, asked by the browser |
//!
//! - **macOS and iOS.** The app's bundle names why it locates
//!   (`NSLocationWhenInUseUsageDescription`, and `NSLocationUsageDescription`
//!   on macOS; in a Viso app, `location` under `[package.permissions]` in
//!   `Viso.toml`). A program run outside a bundle has no reason to show:
//!   the system may answer it without asking anyone.
//! - **Android.** The crate carries its own Java, loaded from memory under
//!   the app's class loader, which needs API 26; the VM and the Activity
//!   Viso's Android backend shows come through `viso-android-env`, and
//!   without them every call answers [`Unsupported`]. The manifest must
//!   declare both location permissions (`location` under
//!   `[package.permissions]`). Asking goes through Viso's activity; a host
//!   activity of another framework answers [`Unsupported`] to the request.
//!   The user may grant only the approximate location, which counts as
//!   granted, its fixes coarse. After one refusal the system may ask once
//!   more, so [`Geolocator::permission`] can answer
//!   [`PermissionState::Prompt`] again until the second refusal.
//! - **Windows.** The location privacy setting decides; Windows 10 1903
//!   and later tell it without asking. A watch reports [`Disabled`] while
//!   the setting or the device's location is off.
//! - **Linux.** GeoClue's agent decides whether the app may locate, so the
//!   permission answers [`PermissionState::Granted`] where GeoClue runs and
//!   a fix it refuses answers [`Denied`]; without GeoClue every call answers
//!   [`Unsupported`]. GeoClue keeps no fix to read, so
//!   [`Geolocator::last_known_position`] answers `None`.
//! - **Web.** The browser asks the user the first time a position is
//!   asked for, which [`Geolocator::request_permission`] does. It keeps no
//!   fix to read either, and opens no settings.
//!
//! [`Unsupported`]: ServiceError::Unsupported
//! [`Denied`]: ServiceError::Denied
//! [`Disabled`]: ServiceError::Disabled
//! [`TimedOut`]: ServiceError::TimedOut
//! [`Failed`]: ServiceError::Failed

#![forbid(unsafe_op_in_unsafe_fn)]

mod geolocator;
mod mock;
mod os;
mod watch;

use std::time::{Duration, SystemTime};

pub use geolocator::Geolocator;
pub use mock::{Call, Mock};
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};
pub use watch::{Next, Watch};

/// How long [`Geolocator::current_position`] waits for a fix before it
/// answers [`ServiceError::TimedOut`].
pub const POSITION_TIMEOUT: Duration = Duration::from_secs(30);

/// Where the device was, as the system fixed it.
///
/// A value the system did not report is `None`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub struct Position {
    /// Degrees north of the equator.
    pub latitude: f64,
    /// Degrees east of the prime meridian.
    pub longitude: f64,
    /// How far off the fix may be, in meters: the radius of its 68%
    /// confidence; `0.0` where the system does not say.
    pub accuracy: f64,
    /// Meters above sea level, or above the WGS 84 ellipsoid where the
    /// system measures from that.
    pub altitude: Option<f64>,
    /// How far off the altitude may be, in meters.
    pub altitude_accuracy: Option<f64>,
    /// The direction of travel, in degrees clockwise from true north.
    pub heading: Option<f64>,
    /// How far off the heading may be, in degrees.
    pub heading_accuracy: Option<f64>,
    /// The speed over ground, in meters a second.
    pub speed: Option<f64>,
    /// How far off the speed may be, in meters a second.
    pub speed_accuracy: Option<f64>,
    /// When the fix was taken.
    pub timestamp: SystemTime,
    /// Whether a mock provider or a simulator made the fix up, where the
    /// system tells (Android, and Apple's systems since 2021).
    pub is_mocked: bool,
}

/// The time now. A page reads the clock through JavaScript, `SystemTime`
/// having no clock there.
fn now() -> SystemTime {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        SystemTime::UNIX_EPOCH + std::time::Duration::from_secs_f64(js_sys::Date::now() / 1000.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        SystemTime::now()
    }
}

impl Position {
    /// A fix at `latitude`, `longitude` taken now, with nothing else
    /// known: for a mock, or a test.
    pub fn new(latitude: f64, longitude: f64) -> Self {
        Self {
            latitude,
            longitude,
            accuracy: 0.0,
            altitude: None,
            altitude_accuracy: None,
            heading: None,
            heading_accuracy: None,
            speed: None,
            speed_accuracy: None,
            timestamp: now(),
            is_mocked: false,
        }
    }

    /// The distance to `other`, in meters, along the earth's surface.
    pub fn distance_to(&self, other: &Position) -> f64 {
        distance_between(
            self.latitude,
            self.longitude,
            other.latitude,
            other.longitude,
        )
    }

    /// The bearing from here to `other`, in degrees clockwise from true
    /// north.
    pub fn bearing_to(&self, other: &Position) -> f64 {
        bearing_between(
            self.latitude,
            self.longitude,
            other.latitude,
            other.longitude,
        )
    }
}

/// How fine a fix to ask for: finer is slower to come and costs more power.
/// Each maps to the nearest the platform has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum LocationAccuracy {
    /// Within about 3 km.
    Lowest,
    /// Within about 1 km.
    Low,
    /// Within about 100 m.
    Medium,
    /// Within about 10 m.
    #[default]
    High,
    /// The finest the device takes.
    Best,
    /// The finest, with the extra sensors navigation uses, where the
    /// platform has such a mode.
    BestForNavigation,
}

/// What a [`Watch`] follows the device with.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocationSettings {
    /// How fine the fixes are.
    pub accuracy: LocationAccuracy,
    /// The meters the device moves before a new fix is reported; `0.0`
    /// reports every fix.
    pub distance_filter: f64,
}

impl Default for LocationSettings {
    fn default() -> Self {
        Self {
            accuracy: LocationAccuracy::High,
            distance_filter: 0.0,
        }
    }
}

/// The mean radius of the earth, in meters.
const EARTH_RADIUS: f64 = 6_371_000.0;

/// The great-circle distance between two coordinates in degrees, in
/// meters, the earth taken as a sphere (within half a percent).
pub fn distance_between(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (phi1, phi2) = (lat1.to_radians(), lat2.to_radians());
    let delta_phi = (lat2 - lat1).to_radians();
    let delta_lambda = (lon2 - lon1).to_radians();
    let a = (delta_phi / 2.0).sin().powi(2)
        + phi1.cos() * phi2.cos() * (delta_lambda / 2.0).sin().powi(2);
    EARTH_RADIUS * 2.0 * a.sqrt().atan2((1.0 - a).sqrt())
}

/// The initial bearing from the first coordinate to the second, in degrees
/// clockwise from true north, in `0..360`.
pub fn bearing_between(lat1: f64, lon1: f64, lat2: f64, lon2: f64) -> f64 {
    let (phi1, phi2) = (lat1.to_radians(), lat2.to_radians());
    let delta_lambda = (lon2 - lon1).to_radians();
    let y = delta_lambda.sin() * phi2.cos();
    let x = phi1.cos() * phi2.sin() - phi1.sin() * phi2.cos() * delta_lambda.cos();
    (y.atan2(x).to_degrees() + 360.0) % 360.0
}

#[cfg(test)]
mod tests {
    use super::*;

    const PARIS: (f64, f64) = (48.8566, 2.3522);
    const LONDON: (f64, f64) = (51.5074, -0.1278);

    #[test]
    fn paris_is_343_km_from_london_either_way() {
        let there = distance_between(PARIS.0, PARIS.1, LONDON.0, LONDON.1);
        let back = distance_between(LONDON.0, LONDON.1, PARIS.0, PARIS.1);
        assert!((there - 343_556.0).abs() < 2_000.0, "{there} m");
        assert!((there - back).abs() < 1e-6);
        assert_eq!(distance_between(PARIS.0, PARIS.1, PARIS.0, PARIS.1), 0.0);
    }

    #[test]
    fn bearings_are_clockwise_from_north() {
        let north = bearing_between(0.0, 0.0, 10.0, 0.0);
        assert!(!(0.001..=359.999).contains(&north), "{north}");
        assert!((bearing_between(0.0, 0.0, 0.0, 10.0) - 90.0).abs() < 0.001);
        assert!((bearing_between(0.0, 0.0, 0.0, -10.0) - 270.0).abs() < 0.001);
        let london = Position::new(LONDON.0, LONDON.1);
        let bearing = Position::new(PARIS.0, PARIS.1).bearing_to(&london);
        assert!((300.0..360.0).contains(&bearing), "{bearing}");
    }
}
