//! macOS backend.
//!
//! SSID and BSSID come from CoreWLAN's [`CWWiFiClient`] — the shared client's
//! default [`CWInterface`] exposes `ssid` / `bssid`, matching the reference
//! plugin's `NetworkInfoPlusPlugin.swift`. Everything address-related
//! (IP/IPv6/submask/broadcast/gateway) is shared with iOS and lives in
//! [`super::apple`].
//!
//! [`CWWiFiClient`]: objc2_core_wlan::CWWiFiClient
//! [`CWInterface`]: objc2_core_wlan::CWInterface

use objc2_core_wlan::CWWiFiClient;

use crate::Result;

// Address getters are identical across Apple platforms.
pub(crate) use super::apple::{
    wifi_broadcast, wifi_gateway_ip, wifi_ip, wifi_ipv6, wifi_submask,
};

/// The SSID of the associated Wi-Fi network via CoreWLAN.
///
/// Returns `Ok(None)` when there is no Wi-Fi interface or it isn't associated
/// to a network (or the SSID is withheld for lack of permission).
pub(crate) fn wifi_name() -> Result<Option<String>> {
    Ok(with_interface(|iface| {
        // SAFETY: `iface` is a live `CWInterface`; `ssid` returns an
        // autoreleased `NSString` or nil.
        unsafe { iface.ssid() }.map(|s| s.to_string())
    }))
}

/// The BSSID (access-point MAC) of the associated Wi-Fi network via CoreWLAN.
///
/// Returns `Ok(None)` when unavailable — note macOS withholds the BSSID unless
/// the app holds the location permission.
pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    Ok(with_interface(|iface| {
        // SAFETY: `iface` is a live `CWInterface`; `bssid` returns an
        // autoreleased `NSString` or nil.
        unsafe { iface.bssid() }.map(|s| s.to_string())
    }))
}

/// Runs `f` with the shared client's default Wi-Fi interface, if one exists.
fn with_interface<T, F>(f: F) -> Option<T>
where
    F: FnOnce(&objc2_core_wlan::CWInterface) -> Option<T>,
{
    // SAFETY: `sharedWiFiClient` returns the process-wide client; `interface`
    // returns the default `CWInterface` or nil. Both are standard CoreWLAN
    // entry points with no additional preconditions.
    let client = unsafe { CWWiFiClient::sharedWiFiClient() };
    let interface = unsafe { client.interface() }?;
    f(&interface)
}
