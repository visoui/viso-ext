//! Multi-platform abstractions for reading the connected Wi-Fi network's name,
//! addresses, subnet mask, gateway, and broadcast address.
//!
//! All types & functions in this crate are platform-independent, so your app
//! code doesn't need to know which backend is in use. Here's how each platform
//! is implemented, in case you're curious:
//!
//! * **Android**: reads `WifiManager` / `ConnectivityManager` over JNI through a
//!   small bundled Java helper. **Minimum API level: 26 (Android 8.0)**.
//! * **iOS**: SSID/BSSID via the (synchronous) CaptiveNetwork
//!   `CNCopyCurrentNetworkInfo`; addresses via `getifaddrs`; gateway via the
//!   routing socket. Requires the Hotspot/Access-WiFi-Information entitlement
//!   and (iOS 13+) location authorization to read the SSID/BSSID.
//! * **macOS**: SSID/BSSID via CoreWLAN's `CWWiFiClient`; addresses via
//!   `getifaddrs` on `en0`; gateway via the routing socket.
//! * **Linux**: talks to NetworkManager over D-Bus
//!   (`org.freedesktop.NetworkManager`).
//! * **Windows**: reads the current Wi-Fi association via `wlanapi` and the
//!   matching adapter addresses via `iphlpapi`.
//!
//! ## Return-value semantics
//!
//! Every getter returns `Ok(Some(value))` when the value is available, and
//! `Ok(None)` when it cannot be determined — for example when the device isn't
//! connected to Wi-Fi, or when the OS withholds the SSID because a required
//! permission or entitlement is missing. An `Err` is only returned when talking
//! to the platform itself fails. This mirrors Flutter's `network_info_plus`,
//! whose getters all return `Future<String?>`.
//!
//! ## Permissions
//!
//! Reading the Wi-Fi **name (SSID)** and **BSSID** is permission-gated on most
//! platforms (location permission on Android/iOS, the Access-WiFi-Information /
//! Hotspot entitlement on Apple). The address getters (IP, subnet, gateway,
//! broadcast) are generally available without those permissions. See the README
//! for the per-platform manifest / entitlement setup.

mod error;
mod os;

pub use error::{Error, Result};

/// A platform-independent handle for reading Wi-Fi network information.
///
/// This is a zero-sized handle; construct one with [`NetworkInfo::new`] and call
/// its methods. Nothing is cached, so every call reads a fresh value.
#[derive(Clone, Copy, Debug, Default)]
pub struct NetworkInfo;

impl NetworkInfo {
    /// Creates a new network-info handle.
    pub fn new() -> Self {
        Self
    }

    /// The name (SSID) of the connected Wi-Fi network, e.g. `"MyHomeWiFi"`.
    ///
    /// Returns `Ok(None)` when not connected to Wi-Fi or when the OS withholds
    /// the SSID because a required permission/entitlement is missing.
    pub fn wifi_name(&self) -> Result<Option<String>> {
        os::wifi_name()
    }

    /// The BSSID (the access point's MAC address) of the connected Wi-Fi
    /// network, e.g. `"00:11:22:33:44:55"`.
    ///
    /// Returns `Ok(None)` when not connected to Wi-Fi or when the OS withholds
    /// the BSSID because a required permission/entitlement is missing.
    pub fn wifi_bssid(&self) -> Result<Option<String>> {
        os::wifi_bssid()
    }

    /// The IPv4 address of the connected Wi-Fi interface, e.g. `"192.168.1.42"`.
    pub fn wifi_ip(&self) -> Result<Option<String>> {
        os::wifi_ip()
    }

    /// The IPv6 address of the connected Wi-Fi interface.
    ///
    /// The zone/scope suffix (e.g. `%en0`) is stripped when present.
    pub fn wifi_ipv6(&self) -> Result<Option<String>> {
        os::wifi_ipv6()
    }

    /// The subnet mask of the connected Wi-Fi network, e.g. `"255.255.255.0"`.
    pub fn wifi_submask(&self) -> Result<Option<String>> {
        os::wifi_submask()
    }

    /// The gateway (router) IPv4 address of the connected Wi-Fi network,
    /// e.g. `"192.168.1.1"`.
    pub fn wifi_gateway_ip(&self) -> Result<Option<String>> {
        os::wifi_gateway_ip()
    }

    /// The broadcast IPv4 address of the connected Wi-Fi network,
    /// e.g. `"192.168.1.255"`.
    pub fn wifi_broadcast(&self) -> Result<Option<String>> {
        os::wifi_broadcast()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn network_info_is_zero_sized() {
        assert_eq!(std::mem::size_of::<NetworkInfo>(), 0);
    }

    #[test]
    fn network_info_constructs() {
        let _ = NetworkInfo::new();
        let _ = NetworkInfo;
    }
}
