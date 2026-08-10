//! Windows backend.
//!
//! A port of the reference plugin's `network_info_plus_windows.dart`:
//!
//! * SSID and BSSID come from the **native Wi-Fi API** (`wlanapi`): open a
//!   client handle, enumerate interfaces, and query each associated interface's
//!   `WLAN_CONNECTION_ATTRIBUTES` (opcode `wlan_intf_opcode_current_connection`).
//!   The SSID is the association's `dot11Ssid`; the BSSID is its `dot11Bssid`.
//! * IP / IPv6 / subnet / gateway come from **IP Helper** (`iphlpapi`):
//!   `GetAdaptersAddresses` produces a list of adapters which we match to the
//!   Wi-Fi interface by converting its GUID to a LUID
//!   (`ConvertInterfaceGuidToLuid`). The unicast address gives the IP and (via
//!   `OnLinkPrefixLength`) the subnet mask; the `GAA_FLAG_INCLUDE_GATEWAYS`
//!   pass gives the gateway.
//! * Broadcast is computed from the IPv4 address and subnet mask.
//!
//! When there's no Wi-Fi interface, or it isn't associated, the getters return
//! `Ok(None)`. Genuine API failures return [`Error::Platform`].

use std::ffi::c_void;
use std::net::{Ipv4Addr, Ipv6Addr};

use windows::Win32::Foundation::{ERROR_SUCCESS, HANDLE};
use windows::Win32::NetworkManagement::IpHelper::{
    ConvertInterfaceGuidToLuid, GAA_FLAG_INCLUDE_GATEWAYS, GET_ADAPTERS_ADDRESSES_FLAGS,
    GetAdaptersAddresses, IP_ADAPTER_ADDRESSES_LH,
};
use windows::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows::Win32::NetworkManagement::WiFi::{
    WLAN_CONNECTION_ATTRIBUTES, WLAN_INTERFACE_INFO_LIST, WLAN_INTF_OPCODE,
    WlanCloseHandle, WlanEnumInterfaces, WlanFreeMemory, WlanOpenHandle, WlanQueryInterface,
    wlan_interface_state_not_ready,
};
use windows::Win32::Networking::WinSock::{
    AF_INET, AF_INET6, ADDRESS_FAMILY, SOCKADDR, SOCKADDR_IN, SOCKADDR_IN6,
};
use windows::core::GUID;

use crate::{Error, Result};

/// `wlan_intf_opcode_current_connection` — queries the current association.
const WLAN_INTF_OPCODE_CURRENT_CONNECTION: WLAN_INTF_OPCODE = WLAN_INTF_OPCODE(7);
/// The client-API version requested from `WlanOpenHandle` (v2.0).
const WLAN_API_VERSION_2_0: u32 = 0x0000_0002;

/// What to extract from the association attributes of the connected interface.
#[derive(Clone, Copy)]
enum WlanField {
    Ssid,
    Bssid,
}

/// What to extract from the adapter addresses of the connected interface.
#[derive(Clone, Copy)]
enum AdapterField {
    /// The first unicast IP (family chosen by the caller).
    Ip(ADDRESS_FAMILY),
    /// The subnet mask derived from the last unicast address' prefix length.
    Submask,
    /// The first gateway IP.
    Gateway,
}

pub(crate) fn wifi_name() -> Result<Option<String>> {
    query_connected_interface(|_guid, attrs| Ok(wlan_value(attrs, WlanField::Ssid)))
}

pub(crate) fn wifi_bssid() -> Result<Option<String>> {
    query_connected_interface(|_guid, attrs| Ok(wlan_value(attrs, WlanField::Bssid)))
}

pub(crate) fn wifi_ip() -> Result<Option<String>> {
    query_connected_interface(|guid, _attrs| adapter_value(guid, AdapterField::Ip(AF_INET)))
}

pub(crate) fn wifi_ipv6() -> Result<Option<String>> {
    query_connected_interface(|guid, _attrs| adapter_value(guid, AdapterField::Ip(AF_INET6)))
}

pub(crate) fn wifi_submask() -> Result<Option<String>> {
    query_connected_interface(|guid, _attrs| adapter_value(guid, AdapterField::Submask))
}

pub(crate) fn wifi_gateway_ip() -> Result<Option<String>> {
    query_connected_interface(|guid, _attrs| adapter_value(guid, AdapterField::Gateway))
}

pub(crate) fn wifi_broadcast() -> Result<Option<String>> {
    let ip = wifi_ip()?;
    let mask = wifi_submask()?;
    Ok(match (ip, mask) {
        (Some(ip), Some(mask)) => broadcast_from(&ip, &mask),
        _ => None,
    })
}

/// Opens a WLAN client handle, enumerates interfaces, and calls `f` with the
/// GUID and current-connection attributes of the first *associated* interface.
///
/// Returns `Ok(None)` when there's no WLAN service, no interface, or no
/// interface is currently associated.
fn query_connected_interface<T, F>(f: F) -> Result<Option<T>>
where
    F: Fn(&GUID, &WLAN_CONNECTION_ATTRIBUTES) -> Result<Option<T>>,
{
    // Open the client handle.
    let mut negotiated = 0u32;
    let mut handle = HANDLE::default();
    // SAFETY: standard `WlanOpenHandle` call; out-params are valid locals.
    let rc = unsafe {
        WlanOpenHandle(WLAN_API_VERSION_2_0, None, &mut negotiated, &mut handle)
    };
    if rc != ERROR_SUCCESS.0 {
        // No WLAN AutoConfig service running / not available.
        return Ok(None);
    }

    let result = query_with_handle(handle, f);

    // SAFETY: `handle` was opened by `WlanOpenHandle` above and is closed once.
    unsafe {
        let _ = WlanCloseHandle(handle, None);
    }
    result
}

/// The body of [`query_connected_interface`] with a live client handle.
fn query_with_handle<T, F>(handle: HANDLE, f: F) -> Result<Option<T>>
where
    F: Fn(&GUID, &WLAN_CONNECTION_ATTRIBUTES) -> Result<Option<T>>,
{
    let mut list_ptr: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
    // SAFETY: `WlanEnumInterfaces` allocates the list and stores it in
    // `list_ptr`, which we free with `WlanFreeMemory` before returning.
    let rc = unsafe { WlanEnumInterfaces(handle, None, &mut list_ptr) };
    if rc != ERROR_SUCCESS.0 || list_ptr.is_null() {
        return Ok(None);
    }

    let result = enumerate_interfaces(handle, list_ptr, f);

    // SAFETY: `list_ptr` came from `WlanEnumInterfaces` and is freed once.
    unsafe { WlanFreeMemory(list_ptr as *const c_void) };
    result
}

/// Walks the enumerated interfaces, querying the current connection of each and
/// invoking `f` for the first associated one.
fn enumerate_interfaces<T, F>(
    handle: HANDLE,
    list_ptr: *const WLAN_INTERFACE_INFO_LIST,
    f: F,
) -> Result<Option<T>>
where
    F: Fn(&GUID, &WLAN_CONNECTION_ATTRIBUTES) -> Result<Option<T>>,
{
    // SAFETY: `list_ptr` is a valid list from `WlanEnumInterfaces`.
    let list = unsafe { &*list_ptr };
    let count = list.dwNumberOfItems as usize;

    // The `InterfaceInfo` field is a 1-length array that actually holds
    // `dwNumberOfItems` entries laid out contiguously after the header.
    let items = list.InterfaceInfo.as_ptr();

    for i in 0..count {
        // SAFETY: `i < count == dwNumberOfItems`, so this element is in bounds.
        let info = unsafe { &*items.add(i) };
        let guid = info.InterfaceGuid;

        let mut data_size = 0u32;
        let mut attrs_ptr: *mut c_void = std::ptr::null_mut();
        // SAFETY: standard `WlanQueryInterface`; on success it allocates the
        // attributes buffer into `attrs_ptr`, freed with `WlanFreeMemory`.
        let rc = unsafe {
            WlanQueryInterface(
                handle,
                &guid,
                WLAN_INTF_OPCODE_CURRENT_CONNECTION,
                None,
                &mut data_size,
                &mut attrs_ptr,
                None,
            )
        };
        if rc != ERROR_SUCCESS.0 || attrs_ptr.is_null() {
            continue;
        }

        // SAFETY: `attrs_ptr` points at a `WLAN_CONNECTION_ATTRIBUTES` allocated
        // by `WlanQueryInterface`.
        let attrs = unsafe { &*(attrs_ptr as *const WLAN_CONNECTION_ATTRIBUTES) };
        let associated = attrs.isState != wlan_interface_state_not_ready;

        let outcome = if associated {
            Some(f(&guid, attrs))
        } else {
            None
        };

        // SAFETY: `attrs_ptr` came from `WlanQueryInterface` and is freed once,
        // after we're done reading `attrs`.
        unsafe { WlanFreeMemory(attrs_ptr) };

        if let Some(res) = outcome {
            return res;
        }
    }
    Ok(None)
}

/// Extracts an SSID or BSSID string from association attributes.
fn wlan_value(attrs: &WLAN_CONNECTION_ATTRIBUTES, field: WlanField) -> Option<String> {
    let assoc = &attrs.wlanAssociationAttributes;
    match field {
        WlanField::Ssid => {
            let ssid = &assoc.dot11Ssid;
            let len = (ssid.uSSIDLength as usize).min(ssid.ucSSID.len());
            let mut bytes = Vec::with_capacity(len);
            for &b in &ssid.ucSSID[..len] {
                if b == 0 {
                    break;
                }
                bytes.push(b);
            }
            if bytes.is_empty() {
                None
            } else {
                Some(String::from_utf8_lossy(&bytes).into_owned())
            }
        }
        WlanField::Bssid => {
            let mac = assoc.dot11Bssid;
            Some(
                mac.iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<Vec<_>>()
                    .join(":"),
            )
        }
    }
}

/// Reads an address-related field of the adapter matching `guid` via
/// `GetAdaptersAddresses`.
fn adapter_value(guid: &GUID, field: AdapterField) -> Result<Option<String>> {
    let family = match field {
        AdapterField::Ip(fam) => fam,
        // Subnet mask and gateway are IPv4-only in the reference.
        AdapterField::Submask | AdapterField::Gateway => AF_INET,
    };
    let flags = match field {
        AdapterField::Gateway => GAA_FLAG_INCLUDE_GATEWAYS,
        _ => GET_ADAPTERS_ADDRESSES_FLAGS(0),
    };

    let buf = get_adapters_addresses(family, flags)?;
    if buf.is_empty() {
        return Ok(None);
    }

    // Find the adapter whose LUID matches the Wi-Fi interface's GUID.
    let target = match interface_luid(guid) {
        Some(l) => l,
        None => return Ok(None),
    };

    // SAFETY: `buf` holds a valid `GetAdaptersAddresses` linked list; we only
    // follow `Next` pointers within it.
    let mut cur = buf.as_ptr() as *const IP_ADAPTER_ADDRESSES_LH;
    while !cur.is_null() {
        let adapter = unsafe { &*cur };
        // SAFETY: `Luid` and `target` are both `NET_LUID_LH` unions; comparing
        // their `Value` fields is the documented identity check.
        let matches = unsafe { adapter.Luid.Value == target.Value };
        if matches {
            return Ok(read_adapter_field(adapter, field));
        }
        cur = adapter.Next;
    }
    Ok(None)
}

/// Reads the requested field from a matched adapter entry.
fn read_adapter_field(adapter: &IP_ADAPTER_ADDRESSES_LH, field: AdapterField) -> Option<String> {
    match field {
        AdapterField::Ip(_) => {
            let unicast = adapter.FirstUnicastAddress;
            if unicast.is_null() {
                return None;
            }
            // SAFETY: `unicast` is non-null and points into the adapter buffer.
            let sockaddr = unsafe { (*unicast).Address.lpSockaddr };
            unsafe { format_sockaddr(sockaddr) }
        }
        AdapterField::Submask => {
            // Match the reference: use the *last* unicast address' prefix.
            let mut unicast = adapter.FirstUnicastAddress;
            if unicast.is_null() {
                return None;
            }
            // SAFETY: walk the non-null unicast chain to its last node.
            unsafe {
                while !(*unicast).Next.is_null() {
                    unicast = (*unicast).Next;
                }
                Some(submask_from_prefix((*unicast).OnLinkPrefixLength))
            }
        }
        AdapterField::Gateway => {
            let gateway = adapter.FirstGatewayAddress;
            if gateway.is_null() {
                return None;
            }
            // SAFETY: `gateway` is non-null and points into the adapter buffer.
            let sockaddr = unsafe { (*gateway).Address.lpSockaddr };
            unsafe { format_sockaddr(sockaddr) }
        }
    }
}

/// Converts a Wi-Fi interface GUID to its `NET_LUID_LH`.
fn interface_luid(guid: &GUID) -> Option<NET_LUID_LH> {
    let mut luid = NET_LUID_LH::default();
    // SAFETY: standard `ConvertInterfaceGuidToLuid`; both args are valid.
    let rc = unsafe { ConvertInterfaceGuidToLuid(guid, &mut luid) };
    if rc.is_ok() { Some(luid) } else { None }
}

/// Calls `GetAdaptersAddresses` twice (size, then fill) and returns the buffer.
fn get_adapters_addresses(
    family: ADDRESS_FAMILY,
    flags: GET_ADAPTERS_ADDRESSES_FLAGS,
) -> Result<Vec<u8>> {
    let mut size = 0u32;
    // First call: fetch required size. `ERROR_BUFFER_OVERFLOW` (111) is
    // expected here and sets `size`.
    // SAFETY: null buffer with a valid `size` out-param asks for the size.
    let _ = unsafe {
        GetAdaptersAddresses(
            family.0 as u32,
            flags,
            None,
            None,
            &mut size,
        )
    };
    if size == 0 {
        return Ok(Vec::new());
    }

    let mut buf = vec![0u8; size as usize];
    // SAFETY: `buf` is `size` bytes and correctly aligned enough for the API,
    // which writes at most `size` bytes.
    let rc = unsafe {
        GetAdaptersAddresses(
            family.0 as u32,
            flags,
            None,
            Some(buf.as_mut_ptr() as *mut IP_ADAPTER_ADDRESSES_LH),
            &mut size,
        )
    };
    if rc != ERROR_SUCCESS.0 {
        return Err(Error::Platform(format!(
            "GetAdaptersAddresses failed: {rc}"
        )));
    }
    Ok(buf)
}

/// Formats a `SOCKADDR` (IPv4 or IPv6) to its textual address, or `None` for
/// unsupported families.
///
/// # Safety
/// `sockaddr` must be null or a valid pointer to a `SOCKADDR` whose `sa_family`
/// describes its storage.
unsafe fn format_sockaddr(sockaddr: *const SOCKADDR) -> Option<String> {
    if sockaddr.is_null() {
        return None;
    }
    // SAFETY: caller guarantees `sockaddr` is valid.
    let family = unsafe { (*sockaddr).sa_family };
    if family == AF_INET {
        // SAFETY: family is AF_INET, so the storage is a `SOCKADDR_IN`.
        let sin = unsafe { &*(sockaddr as *const SOCKADDR_IN) };
        // SAFETY: reading the 4 address octets from the union is valid.
        let octets = unsafe { sin.sin_addr.S_un.S_addr.to_ne_bytes() };
        Some(Ipv4Addr::from(octets).to_string())
    } else if family == AF_INET6 {
        // SAFETY: family is AF_INET6, so the storage is a `SOCKADDR_IN6`.
        let sin6 = unsafe { &*(sockaddr as *const SOCKADDR_IN6) };
        // SAFETY: reading the 16 address bytes from the union is valid.
        let bytes = unsafe { sin6.sin6_addr.u.Byte };
        Some(Ipv6Addr::from(bytes).to_string())
    } else {
        None
    }
}

/// Builds a dotted-decimal subnet mask from a network prefix length.
fn submask_from_prefix(prefix: u8) -> String {
    let mask: u32 = if prefix == 0 {
        0
    } else if prefix >= 32 {
        0xffff_ffff
    } else {
        0xffff_ffffu32 << (32 - prefix)
    };
    Ipv4Addr::from(mask.to_be_bytes()).to_string()
}

/// Computes the broadcast address as `ip | ~mask`, octet-wise (matching the
/// reference's per-octet `ip | (~subnet & 0xff)`).
fn broadcast_from(ip: &str, mask: &str) -> Option<String> {
    let ip: Ipv4Addr = ip.parse().ok()?;
    let mask: Ipv4Addr = mask.parse().ok()?;
    let ip = ip.octets();
    let mask = mask.octets();
    let out = [
        ip[0] | !mask[0],
        ip[1] | !mask[1],
        ip[2] | !mask[2],
        ip[3] | !mask[3],
    ];
    Some(Ipv4Addr::from(out).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn submask_from_common_prefixes() {
        assert_eq!(submask_from_prefix(24), "255.255.255.0");
        assert_eq!(submask_from_prefix(16), "255.255.0.0");
        assert_eq!(submask_from_prefix(0), "0.0.0.0");
        assert_eq!(submask_from_prefix(32), "255.255.255.255");
    }

    #[test]
    fn broadcast_is_ip_or_inverted_mask() {
        assert_eq!(
            broadcast_from("192.168.1.42", "255.255.255.0").as_deref(),
            Some("192.168.1.255")
        );
        assert_eq!(
            broadcast_from("10.0.0.5", "255.0.0.0").as_deref(),
            Some("10.255.255.255")
        );
    }
}
