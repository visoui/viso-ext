//! Linux backend.
//!
//! Talks to [NetworkManager] over the system D-Bus, mirroring the reference
//! plugin's `network_info_plus_linux.dart` (which uses the `nm` package):
//!
//! * The **primary connection** is NetworkManager's `PrimaryConnection`
//!   property (an `org.freedesktop.NetworkManager.Connection.Active` object).
//! * **SSID / name** = the active connection's `Id`.
//! * **IPv4 / IPv6** = the first entry's `address` in the `AddressData` of the
//!   connection's `Ip4Config` / `Ip6Config`.
//! * **Subnet mask** = derived from the first IPv4 entry's `prefix`.
//! * **Gateway** = the `Ip4Config`'s `Gateway`.
//! * **Broadcast** = IPv4 address OR'd with the inverted mask.
//! * **BSSID** = the `PermHwAddress` of the connection's wireless device.
//!
//! If NetworkManager isn't available (not installed / not running), calls fail
//! with [`Error::Platform`]. When there's simply no matching value (not
//! connected, no wireless device, ...) the getters return `Ok(None)`.
//!
//! [NetworkManager]: https://networkmanager.dev/docs/api/latest/

use std::collections::HashMap;

use zbus::blocking::{Connection, Proxy};
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::Result;

const NM_DEST: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const ACTIVE_CONNECTION_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const IP4_CONFIG_IFACE: &str = "org.freedesktop.NetworkManager.IP4Config";
const IP6_CONFIG_IFACE: &str = "org.freedesktop.NetworkManager.IP6Config";
const DEVICE_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";

/// One entry of an `IPxConfig`'s `AddressData` (`a{sv}`), e.g.
/// `{ "address": "192.168.1.42", "prefix": 24 }`.
type AddressData = Vec<HashMap<String, OwnedValue>>;

/// A proxy onto NetworkManager's current primary active connection, or `None`
/// when there is no primary connection (the empty `/` object path).
fn primary_connection(connection: &Connection) -> Result<Option<OwnedObjectPath>> {
    let nm = Proxy::new(connection, NM_DEST, NM_PATH, NM_IFACE)?;
    let primary: OwnedObjectPath = nm.get_property("PrimaryConnection")?;
    // NetworkManager reports "/" when there is no primary connection.
    if primary.as_str() == "/" {
        Ok(None)
    } else {
        Ok(Some(primary))
    }
}

/// Reads a single property of the primary active connection, mapping "no
/// primary connection" to `Ok(None)`.
fn with_active_connection<T, F>(f: F) -> Result<Option<T>>
where
    F: FnOnce(&Connection, &Proxy<'_>) -> Result<Option<T>>,
{
    let connection = Connection::system()?;
    let Some(path) = primary_connection(&connection)? else {
        return Ok(None);
    };
    let active = Proxy::new(&connection, NM_DEST, path.as_str(), ACTIVE_CONNECTION_IFACE)?;
    f(&connection, &active)
}

/// The `Ip4Config` / `Ip6Config` object path of an active connection, if set.
fn ip_config_path(active: &Proxy<'_>, property: &str) -> Option<OwnedObjectPath> {
    let path: OwnedObjectPath = active.get_property(property).ok()?;
    if path.as_str() == "/" {
        None
    } else {
        Some(path)
    }
}

/// The `AddressData` of an IP config object.
fn address_data(connection: &Connection, path: &str, iface: &str) -> Option<AddressData> {
    let proxy = Proxy::new(connection, NM_DEST, path, iface).ok()?;
    proxy.get_property("AddressData").ok()
}

/// The `address` string of the first `AddressData` entry.
fn first_address(data: &AddressData) -> Option<String> {
    let entry = data.first()?;
    let value = entry.get("address")?;
    String::try_from(value.try_clone().ok()?).ok()
}

/// The `prefix` (network prefix length) of the first `AddressData` entry.
fn first_prefix(data: &AddressData) -> Option<u32> {
    let entry = data.first()?;
    let value = entry.get("prefix")?;
    u32::try_from(value.try_clone().ok()?).ok()
}

pub(crate) fn wifi_name() -> Result<Option<String>> {
    with_active_connection(|_conn, active| Ok(active.get_property("Id").ok()))
}

pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        // Find the connection's wireless device and read its permanent MAC.
        let devices: Vec<OwnedObjectPath> = match active.get_property("Devices") {
            Ok(d) => d,
            Err(_) => return Ok(None),
        };
        for dev in &devices {
            // `Device.Wireless` only exists on wireless devices; a successful
            // `PermHwAddress` read identifies the Wi-Fi device.
            if let Ok(wireless) =
                Proxy::new(conn, NM_DEST, dev.as_str(), DEVICE_WIRELESS_IFACE)
                && let Ok(mac) = wireless.get_property::<String>("PermHwAddress")
                && !mac.is_empty()
            {
                return Ok(Some(mac));
            }
        }
        Ok(None)
    })
}

pub(crate) fn wifi_ip() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        let Some(path) = ip_config_path(active, "Ip4Config") else {
            return Ok(None);
        };
        Ok(address_data(conn, path.as_str(), IP4_CONFIG_IFACE).and_then(|d| first_address(&d)))
    })
}

pub(crate) fn wifi_ipv6() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        let Some(path) = ip_config_path(active, "Ip6Config") else {
            return Ok(None);
        };
        Ok(address_data(conn, path.as_str(), IP6_CONFIG_IFACE).and_then(|d| first_address(&d)))
    })
}

pub(crate) fn wifi_submask() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        let Some(path) = ip_config_path(active, "Ip4Config") else {
            return Ok(None);
        };
        let Some(data) = address_data(conn, path.as_str(), IP4_CONFIG_IFACE) else {
            return Ok(None);
        };
        Ok(first_prefix(&data).map(submask_from_prefix))
    })
}

pub(crate) fn wifi_gateway_ip() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        let Some(path) = ip_config_path(active, "Ip4Config") else {
            return Ok(None);
        };
        let proxy = Proxy::new(conn, NM_DEST, path.as_str(), IP4_CONFIG_IFACE)?;
        let gateway: String = match proxy.get_property("Gateway") {
            Ok(g) => g,
            Err(_) => return Ok(None),
        };
        // NetworkManager reports an empty gateway string when there is none.
        Ok(if gateway.is_empty() {
            None
        } else {
            Some(gateway)
        })
    })
}

pub(crate) fn wifi_broadcast() -> Result<Option<String>> {
    with_active_connection(|conn, active| {
        let Some(path) = ip_config_path(active, "Ip4Config") else {
            return Ok(None);
        };
        let Some(data) = address_data(conn, path.as_str(), IP4_CONFIG_IFACE) else {
            return Ok(None);
        };
        let (Some(address), Some(prefix)) = (first_address(&data), first_prefix(&data)) else {
            return Ok(None);
        };
        Ok(broadcast_from(&address, prefix))
    })
}

/// Renders a big-endian IPv4 `u32` to dotted-decimal.
fn u32_to_ip(addr: u32) -> String {
    format!(
        "{}.{}.{}.{}",
        (addr >> 24) & 0xff,
        (addr >> 16) & 0xff,
        (addr >> 8) & 0xff,
        addr & 0xff,
    )
}

/// Parses dotted-decimal IPv4 into a big-endian `u32`. Returns `None` on any
/// malformed octet.
fn ip_to_u32(ip: &str) -> Option<u32> {
    let mut octets = [0u32; 4];
    let mut count = 0;
    for (i, part) in ip.split('.').enumerate() {
        if i >= 4 {
            return None;
        }
        octets[i] = part.parse::<u8>().ok()? as u32;
        count += 1;
    }
    if count != 4 {
        return None;
    }
    Some(octets[0] << 24 | octets[1] << 16 | octets[2] << 8 | octets[3])
}

/// Builds a dotted-decimal subnet mask from a network prefix length, e.g.
/// `24 -> "255.255.255.0"`, matching the reference's
/// `0xffffffff >> (32 - prefix)` (interpreted big-endian).
fn submask_from_prefix(prefix: u32) -> String {
    let mask: u32 = if prefix == 0 {
        0
    } else if prefix >= 32 {
        0xffff_ffff
    } else {
        0xffff_ffffu32 << (32 - prefix)
    };
    u32_to_ip(mask)
}

/// Computes the broadcast address from an IPv4 address and prefix:
/// `address | ~mask`, matching the reference's `ip | (mask ^ 0xffffffff)`.
fn broadcast_from(address: &str, prefix: u32) -> Option<String> {
    let ip = ip_to_u32(address)?;
    let mask = ip_to_u32(&submask_from_prefix(prefix))?;
    Some(u32_to_ip(ip | !mask))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submask_from_common_prefixes() {
        assert_eq!(submask_from_prefix(24), "255.255.255.0");
        assert_eq!(submask_from_prefix(16), "255.255.0.0");
        assert_eq!(submask_from_prefix(8), "255.0.0.0");
        assert_eq!(submask_from_prefix(32), "255.255.255.255");
        assert_eq!(submask_from_prefix(0), "0.0.0.0");
    }

    #[test]
    fn broadcast_is_ip_or_inverted_mask() {
        assert_eq!(
            broadcast_from("192.168.1.42", 24).as_deref(),
            Some("192.168.1.255")
        );
        assert_eq!(
            broadcast_from("10.0.0.5", 8).as_deref(),
            Some("10.255.255.255")
        );
    }

    #[test]
    fn ip_roundtrip() {
        let v = ip_to_u32("192.168.1.42").unwrap();
        assert_eq!(u32_to_ip(v), "192.168.1.42");
    }

    #[test]
    fn ip_parse_rejects_malformed() {
        assert!(ip_to_u32("192.168.1").is_none());
        assert!(ip_to_u32("192.168.1.256").is_none());
        assert!(ip_to_u32("192.168.1.1.1").is_none());
    }
}
