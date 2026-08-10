use crate::{BatteryState, Error, Result, Subscription, WatchCallback};

pub(crate) fn level() -> Result<u8> {
    Err(Error::Unsupported)
}

pub(crate) fn state() -> Result<BatteryState> {
    Err(Error::Unsupported)
}

pub(crate) fn is_in_power_save_mode() -> Result<bool> {
    Err(Error::Unsupported)
}

pub(crate) fn watch_state(_on_change: WatchCallback) -> Result<Subscription> {
    Err(Error::Unsupported)
}
