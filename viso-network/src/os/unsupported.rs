//! The authoritative backend contract.
//!
//! Every platform backend must expose exactly these seven functions with these
//! signatures. On unsupported platforms they all return
//! [`Error::Unsupported`](crate::Error::Unsupported).

use crate::{Error, Result};

pub(crate) fn wifi_name() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_ip() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_ipv6() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_submask() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_gateway_ip() -> Result<Option<String>> {
    Err(Error::Unsupported)
}

pub(crate) fn wifi_broadcast() -> Result<Option<String>> {
    Err(Error::Unsupported)
}
