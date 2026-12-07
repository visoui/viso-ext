//! The call's routes on this platform.

use crate::route::Route;
use crate::{Error, Result, Subscription};

pub(crate) fn routes() -> Vec<Route> {
    Vec::new()
}

pub(crate) fn route() -> Option<Route> {
    None
}

pub(crate) fn set_route(_route: &Route) -> Result<()> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_routes(_on_change: Box<dyn FnMut() + Send>) -> Result<Subscription> {
    Err(Error::Unsupported)
}

pub(crate) fn hand_session_to_system(_handed: bool) {}

pub(crate) fn system_session_active(_active: bool) {}
