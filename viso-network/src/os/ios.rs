//! iOS backend.
//!
//! SSID and BSSID come from the (synchronous) CaptiveNetwork API
//! [`CNCopyCurrentNetworkInfo`], mirroring the reference plugin's
//! `FPPCaptiveNetworkInfoProvider.m`: enumerate the supported interfaces with
//! [`CNCopySupportedInterfaces`], then read the current network dictionary of
//! the first one and pull out the `SSID` / `BSSID` keys. Everything
//! address-related (IP/IPv6/submask/broadcast/gateway) is shared with macOS and
//! lives in [`super::apple`].
//!
//! Reading these values requires the `com.apple.developer.networking.wifi-info`
//! entitlement and (iOS 13+) the user's location authorization; without them
//! the OS returns nil and these getters yield `Ok(None)`.
//!
//! [`CNCopyCurrentNetworkInfo`]: objc2_system_configuration::CNCopyCurrentNetworkInfo
//! [`CNCopySupportedInterfaces`]: objc2_system_configuration::CNCopySupportedInterfaces

use std::ffi::c_void;

use objc2_core_foundation::CFString;
// `CNCopyCurrentNetworkInfo` is deprecated but is the synchronous API that
// matches this crate's blocking getters; the async `NEHotspotNetwork`
// alternative doesn't fit. We deliberately keep using it.
#[allow(deprecated)]
use objc2_system_configuration::CNCopyCurrentNetworkInfo;
use objc2_system_configuration::{
    CNCopySupportedInterfaces, kCNNetworkInfoKeyBSSID, kCNNetworkInfoKeySSID,
};

use crate::Result;

// Address getters are identical across Apple platforms.
pub(crate) use super::apple::{
    wifi_broadcast, wifi_gateway_ip, wifi_ip, wifi_ipv6, wifi_submask,
};

/// The SSID of the connected Wi-Fi network via CaptiveNetwork.
pub(crate) fn wifi_name() -> Result<Option<String>> {
    // SAFETY: `kCNNetworkInfoKeySSID` is a valid CoreFoundation constant string.
    Ok(current_network_value(unsafe { kCNNetworkInfoKeySSID }))
}

/// The BSSID (access-point MAC) of the connected Wi-Fi network via
/// CaptiveNetwork.
pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    // SAFETY: `kCNNetworkInfoKeyBSSID` is a valid CoreFoundation constant string.
    Ok(current_network_value(unsafe { kCNNetworkInfoKeyBSSID }))
}

/// Reads `key` out of the current network-info dictionary of the first
/// CaptiveNetwork-supported interface, returning it as an owned `String`.
fn current_network_value(key: &CFString) -> Option<String> {
    // The list of interfaces CaptiveNetworkSupport monitors (typically `en0`).
    let interfaces = CNCopySupportedInterfaces()?;
    if interfaces.count() == 0 {
        return None;
    }

    // SAFETY: index 0 is in bounds (count > 0); the array holds `CFString`
    // interface names, so the returned pointer is a valid `CFString`.
    let iface_ptr = unsafe { interfaces.value_at_index(0) } as *const CFString;
    if iface_ptr.is_null() {
        return None;
    }
    // SAFETY: `iface_ptr` is non-null and points at a `CFString` owned by
    // `interfaces`, which outlives this borrow.
    let iface_name = unsafe { &*iface_ptr };

    // `CNCopyCurrentNetworkInfo` is a safe wrapper (see the import note on why
    // we accept the deprecation); it returns an owned dictionary or nil.
    #[allow(deprecated)]
    let info = CNCopyCurrentNetworkInfo(iface_name)?;

    // SAFETY: `key` is a valid CFString; `value` returns a borrowed value
    // pointer (or null) owned by `info`. The value under the SSID/BSSID keys is
    // a `CFString` per the documented dictionary schema.
    let value_ptr = unsafe { info.value(key as *const CFString as *const c_void) };
    if value_ptr.is_null() {
        return None;
    }
    // SAFETY: non-null and a `CFString` per the schema; borrowed from `info`,
    // which is alive for this scope.
    let value = unsafe { &*(value_ptr as *const CFString) };
    Some(value.to_string())
}
