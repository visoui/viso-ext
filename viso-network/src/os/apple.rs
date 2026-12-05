//! Shared Apple (iOS + macOS) address reads.
//!
//! SSID/BSSID differ between the two OSes (CoreWLAN on macOS, CaptiveNetwork on
//! iOS) and live in `macos.rs` / `ios.rs`. Everything address-related is common
//! and lives here:
//!
//! * IPv4 / IPv6 / subnet mask / broadcast come from [`getifaddrs`], filtering
//!   to the Wi-Fi interface(s), mirroring the reference plugin's
//!   `enumerateWifiAddresses` (Objective-C) / `withWifiInterface` (Swift).
//! * The default gateway is read from the kernel routing table via `sysctl`
//!   (`NET_RT_FLAGS` / `RTF_GATEWAY`), a straight port of the reference's
//!   `getdefaultgateway` / macOS `getDefaultGateway`.
//!
//! [`getifaddrs`]: https://man7.org/linux/man-pages/man3/getifaddrs.3.html

use std::ffi::{CStr, c_int};

use crate::Result;

/// Which `sockaddr` field of an interface to format.
#[derive(Clone, Copy)]
enum AddrField {
    /// The interface address itself (`ifa_addr`).
    Address,
    /// The netmask (`ifa_netmask`).
    Netmask,
    /// The broadcast/destination address (`ifa_dstaddr`).
    Broadcast,
}

/// Renders a `sockaddr` to its numeric string form (like `inet_ntop`) via
/// `getnameinfo(NI_NUMERICHOST)`, matching the reference's
/// `descriptionForAddress`.
///
/// # Safety
/// `addr` must be a valid, non-null pointer to a `sockaddr` whose `sa_len` /
/// `sa_family` correctly describe its storage.
unsafe fn description_for_address(addr: *const libc::sockaddr) -> Option<String> {
    if addr.is_null() {
        return None;
    }
    let mut host = [0 as libc::c_char; libc::NI_MAXHOST as usize];
    // SAFETY: `addr` is valid per the caller's contract; `host` is a stack
    // buffer of `NI_MAXHOST` bytes, and we pass its true length.
    let rc = unsafe {
        libc::getnameinfo(
            addr,
            (*addr).sa_len as libc::socklen_t,
            host.as_mut_ptr(),
            host.len() as libc::socklen_t,
            std::ptr::null_mut(),
            0,
            libc::NI_NUMERICHOST,
        )
    };
    if rc != 0 {
        return None;
    }
    // SAFETY: `getnameinfo` NUL-terminates `host` on success.
    let s = unsafe { CStr::from_ptr(host.as_ptr()) }
        .to_string_lossy()
        .into_owned();
    if s.is_empty() { None } else { Some(s) }
}

/// Returns whether an interface name identifies the Wi-Fi interface.
///
/// The reference uses `strncmp(name, "en", 2) == 0` on iOS (any `en*`) and an
/// exact `en0` match on macOS. macOS is stricter, so we accept `en0` there and
/// any `en*` on iOS.
fn is_wifi_interface(name: &str) -> bool {
    if cfg!(target_os = "macos") {
        name == "en0"
    } else {
        name.starts_with("en")
    }
}

/// Walks the `getifaddrs` list, invoking `f` with each Wi-Fi interface entry
/// matching `family`, and returns the first `Some` the callback produces.
///
/// This is the Rust equivalent of the reference's `enumerateWifiAddresses:` /
/// `withWifiInterface(family:)`.
fn with_wifi_interface<F>(family: c_int, mut f: F) -> Option<String>
where
    F: FnMut(&libc::ifaddrs) -> Option<String>,
{
    let mut ifap: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` fills `ifap` with an owned linked list on success (0)
    // that we free with `freeifaddrs` before returning.
    if unsafe { libc::getifaddrs(&mut ifap) } != 0 || ifap.is_null() {
        return None;
    }

    let mut result = None;
    let mut cur = ifap;
    // SAFETY: we only dereference non-null nodes and follow `ifa_next` until
    // null, exactly as the C reference does.
    while !cur.is_null() {
        let ifa = unsafe { &*cur };
        cur = ifa.ifa_next;

        if ifa.ifa_addr.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` is non-null per the check above.
        let sa_family = unsafe { (*ifa.ifa_addr).sa_family } as c_int;
        if sa_family != family {
            continue;
        }
        if ifa.ifa_name.is_null() {
            continue;
        }
        // SAFETY: `ifa_name` is a NUL-terminated C string owned by the list.
        let name = unsafe { CStr::from_ptr(ifa.ifa_name) }.to_string_lossy();
        if !is_wifi_interface(&name) {
            continue;
        }
        if let Some(value) = f(ifa) {
            result = Some(value);
            break;
        }
    }

    // SAFETY: `ifap` was returned by `getifaddrs` and is freed exactly once.
    unsafe { libc::freeifaddrs(ifap) };
    result
}

/// The IPv4 address of the Wi-Fi interface (`ifa_addr`, `AF_INET`).
pub(crate) fn wifi_ip() -> Result<Option<String>> {
    Ok(read_address(libc::AF_INET, AddrField::Address))
}

/// The IPv6 address of the Wi-Fi interface (`ifa_addr`, `AF_INET6`), with any
/// `%zone` suffix stripped.
pub(crate) fn wifi_ipv6() -> Result<Option<String>> {
    Ok(read_address(libc::AF_INET6, AddrField::Address).map(strip_zone))
}

/// The subnet mask of the Wi-Fi interface (`ifa_netmask`, `AF_INET`).
pub(crate) fn wifi_submask() -> Result<Option<String>> {
    Ok(read_address(libc::AF_INET, AddrField::Netmask))
}

/// The broadcast address of the Wi-Fi interface (`ifa_dstaddr`, `AF_INET`).
pub(crate) fn wifi_broadcast() -> Result<Option<String>> {
    Ok(read_address(libc::AF_INET, AddrField::Broadcast))
}

/// Reads and formats the requested `field` of the Wi-Fi interface for `family`.
fn read_address(family: c_int, field: AddrField) -> Option<String> {
    with_wifi_interface(family, |ifa| {
        let sa = match field {
            AddrField::Address => ifa.ifa_addr,
            AddrField::Netmask => ifa.ifa_netmask,
            AddrField::Broadcast => ifa.ifa_dstaddr,
        };
        // SAFETY: `sa` is either null (handled inside) or a valid `sockaddr`
        // owned by the `getifaddrs` list, valid for this callback's duration.
        unsafe { description_for_address(sa) }
    })
}

/// Strips a trailing `%zone` scope identifier from an IPv6 literal.
fn strip_zone(addr: String) -> String {
    match addr.split_once('%') {
        Some((base, _zone)) => base.to_string(),
        None => addr,
    }
}

/// `RTF_GATEWAY` of `<net/route.h>`: the route goes through a gateway.
const RTF_GATEWAY: c_int = 0x2;

/// `struct rt_msghdr` of XNU's `<net/route.h>`, the header of each message in
/// a routing-table dump. The iOS SDK leaves that header out, so libc declares
/// it for macOS only; the kernel lays it out the same on both.
#[repr(C)]
#[allow(dead_code)]
struct RtMsghdr {
    rtm_msglen: u16,
    rtm_version: u8,
    rtm_type: u8,
    rtm_index: u16,
    rtm_flags: c_int,
    rtm_addrs: c_int,
    rtm_pid: libc::pid_t,
    rtm_seq: c_int,
    rtm_errno: c_int,
    rtm_use: c_int,
    rtm_inits: u32,
    /// `struct rt_metrics`: fourteen 32-bit fields.
    rtm_rmx: [u32; 14],
}

const _: () = assert!(std::mem::size_of::<RtMsghdr>() == 92);

/// The default IPv4 gateway, read from the kernel routing table.
///
/// A port of the reference's macOS `getDefaultGateway` (and the iOS
/// `getdefaultgateway` C helper): dump the routing table with
/// `sysctl(NET_RT_FLAGS, RTF_GATEWAY)`, then for each `rt_msghdr` extract the
/// destination and gateway sockaddrs and return the gateway of the default
/// (`AF_INET`) route.
pub(crate) fn wifi_gateway_ip() -> Result<Option<String>> {
    let mut mib: [c_int; 6] = [
        libc::CTL_NET,
        libc::PF_ROUTE,
        0,
        libc::AF_INET,
        libc::NET_RT_FLAGS,
        RTF_GATEWAY,
    ];

    // First call: ask for the required buffer size.
    let mut len: libc::size_t = 0;
    // SAFETY: `mib` is a valid 6-element MIB; passing a null buffer with a
    // `&mut len` asks the kernel for the needed size.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            std::ptr::null_mut(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
        || len == 0
    {
        return Ok(None);
    }

    // Second call: fill the buffer.
    let mut buf = vec![0u8; len];
    // SAFETY: `buf` is `len` bytes; the kernel writes at most `len` bytes and
    // updates `len` to the amount written.
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            mib.len() as libc::c_uint,
            buf.as_mut_ptr() as *mut libc::c_void,
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return Ok(None);
    }
    buf.truncate(len);

    Ok(parse_default_gateway(&buf))
}

/// Parses a routing-table dump (a sequence of `rt_msghdr` + trailing sockaddrs)
/// and returns the gateway of the default IPv4 route, if any.
fn parse_default_gateway(buf: &[u8]) -> Option<String> {
    let hdr_size = std::mem::size_of::<RtMsghdr>();
    let mut offset = 0usize;

    while offset + hdr_size <= buf.len() {
        // SAFETY: we've checked there are at least `hdr_size` bytes remaining;
        // `RtMsghdr` is `repr(C)` and the kernel laid it out here.
        let rtm = unsafe { &*(buf.as_ptr().add(offset) as *const RtMsghdr) };
        let msglen = rtm.rtm_msglen as usize;
        if msglen == 0 || offset + msglen > buf.len() {
            break;
        }

        // Only the default route has both a destination and a gateway.
        const RTA_DST: c_int = 0x1;
        const RTA_GATEWAY: c_int = 0x2;
        if rtm.rtm_addrs & RTA_DST != 0 && rtm.rtm_addrs & RTA_GATEWAY != 0 {
            // The sockaddrs follow the header, in ascending RTAX order. DST is
            // first (bit 0), GATEWAY second (bit 1).
            let mut sa_ptr = unsafe { buf.as_ptr().add(offset + hdr_size) };
            let end = unsafe { buf.as_ptr().add(offset + msglen) };

            let dst = sa_ptr as *const libc::sockaddr;
            // Advance past DST to reach GATEWAY.
            sa_ptr = advance_sockaddr(sa_ptr, end);
            let gateway = sa_ptr as *const libc::sockaddr;

            if !dst.is_null() && !gateway.is_null() && (gateway as *const u8) < end {
                // SAFETY: both pointers sit within `buf` and reference kernel
                // sockaddrs; `sa_family`/`sa_len` describe their storage.
                let dst_family = unsafe { (*dst).sa_family } as c_int;
                let gw_family = unsafe { (*gateway).sa_family } as c_int;
                if dst_family == libc::AF_INET
                    && gw_family == libc::AF_INET
                    && let Some(addr) = unsafe { description_for_address(gateway) }
                {
                    return Some(addr);
                }
            }
        }

        offset += msglen;
    }
    None
}

/// Advances a raw pointer past one sockaddr, honoring `sa_len` with the same
/// `long`-alignment round-up the reference uses. Never advances past `end`.
fn advance_sockaddr(ptr: *const u8, end: *const u8) -> *const u8 {
    if ptr >= end {
        return end;
    }
    // SAFETY: `ptr < end` and points at a `sockaddr`; reading `sa_len` (the
    // first byte on BSD-family layouts) is in-bounds.
    let sa_len = unsafe { (*(ptr as *const libc::sockaddr)).sa_len } as usize;
    let step = roundup(sa_len);
    // SAFETY: clamped so the result never exceeds `end`.
    unsafe { ptr.add(step.min((end as usize).saturating_sub(ptr as usize))) }
}

/// Rounds a sockaddr length up to the platform's `long` alignment, matching the
/// reference's `roundup` (`ROUNDUP`) helper. A length of `0` rounds up to one
/// `long`, as the BSD routing code does.
fn roundup(a: usize) -> usize {
    let align = std::mem::size_of::<libc::c_long>();
    if a > 0 {
        1 + ((a - 1) | (align - 1))
    } else {
        align
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_ipv6_zone() {
        assert_eq!(strip_zone("fe80::1%en0".to_string()), "fe80::1");
        assert_eq!(strip_zone("::1".to_string()), "::1");
    }

    #[test]
    fn roundup_matches_reference() {
        let align = std::mem::size_of::<libc::c_long>();
        assert_eq!(roundup(0), align);
        // Anything in 1..=align rounds up to exactly one `long`.
        assert_eq!(roundup(1), align);
        assert_eq!(roundup(align), align);
        // Just over a boundary rounds up to two `long`s.
        assert_eq!(roundup(align + 1), align * 2);
    }

    #[test]
    fn is_wifi_interface_filter() {
        if cfg!(target_os = "macos") {
            assert!(is_wifi_interface("en0"));
            assert!(!is_wifi_interface("en1"));
        } else {
            assert!(is_wifi_interface("en0"));
            assert!(is_wifi_interface("en1"));
        }
        assert!(!is_wifi_interface("lo0"));
    }
}
