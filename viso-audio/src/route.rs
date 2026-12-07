//! Where a call's sound goes and comes from: the earpiece, the speaker, a
//! wired or Bluetooth headset. Phones choose among them for the call
//! session ([`Session::Call`](crate::Session::Call)); elsewhere the
//! system's default devices serve, and there are no routes to choose.
//!
//! The audio session may be handed to the system's call integration
//! (CallKit), which activates it as a call's sound starts and deactivates
//! it as the call ends.

use crate::{Result, Subscription};

/// What a route is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum RouteKind {
    /// The phone's receiver, held to the ear, with its microphone.
    Earpiece,
    /// The loudspeaker, with the phone's microphone.
    Speaker,
    /// Headphones or a headset plugged in: a jack, USB.
    Wired,
    /// A Bluetooth headset, hands-free set or car.
    Bluetooth,
    /// Something else the system offers: AirPlay, a hearing aid.
    Other,
}

/// A route a call's sound may take.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Route {
    /// What names it while it is there.
    pub id: String,
    pub kind: RouteKind,
    /// Its name, for people: "iPhone", "Speaker", a headset's own.
    pub name: String,
}

/// The routes a call's sound may take now.
pub fn routes() -> Vec<Route> {
    imp::routes()
}

/// The route it takes now, where it takes one.
pub fn route() -> Option<Route> {
    imp::route()
}

/// Sends the call's sound through `route`, and takes its microphone where
/// the route has one, until another is chosen or the route goes. Where
/// there are no routes, [`Error::Unsupported`](crate::Error::Unsupported).
pub fn set_route(route: &Route) -> Result<()> {
    imp::set_route(route)
}

/// Calls `on_change` on a background thread whenever a route comes or
/// goes or the one taken changes; [`routes`] and [`route`] then tell.
pub fn watch_routes(on_change: impl FnMut() + Send + 'static) -> Result<Subscription> {
    imp::watch_routes(Box::new(on_change))
}

/// Hands the audio session to the system's call integration, or takes it
/// back. While it is handed, the crate sets the session up for the call
/// but neither activates nor deactivates it; streams opened before the
/// system activates it wait, held, until [`system_session_active`] says
/// it did. Only iOS has such a session; elsewhere nothing changes.
pub fn hand_session_to_system(handed: bool) {
    imp::hand_session_to_system(handed);
}

/// The system activated the session handed to it, or deactivated it: the
/// streams held for it play, or are held.
pub fn system_session_active(active: bool) {
    imp::system_session_active(active);
}

#[cfg(target_os = "ios")]
use crate::imp::route as imp;
#[cfg(target_os = "android")]
use crate::imp::route as imp;
#[cfg(not(any(target_os = "ios", target_os = "android")))]
use none as imp;

/// No routes to choose: the system's default devices serve.
#[cfg(not(any(target_os = "ios", target_os = "android")))]
mod none {
    use super::Route;
    use crate::{Error, Result, Subscription};

    pub(super) fn routes() -> Vec<Route> {
        Vec::new()
    }

    pub(super) fn route() -> Option<Route> {
        None
    }

    pub(super) fn set_route(_route: &Route) -> Result<()> {
        Err(Error::Unsupported)
    }

    pub(super) fn watch_routes(_on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
        Err(Error::Unsupported)
    }

    pub(super) fn hand_session_to_system(_handed: bool) {}

    pub(super) fn system_session_active(_active: bool) {}
}
