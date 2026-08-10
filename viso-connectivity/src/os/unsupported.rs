use crate::{ConnectivityType, Error, Result, Subscription, WatchCallback};

pub(crate) fn check() -> Result<Vec<ConnectivityType>> {
    Err(Error::Unsupported)
}

pub(crate) fn watch(_on_change: WatchCallback) -> Result<Subscription> {
    Err(Error::Unsupported)
}
