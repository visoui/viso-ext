//! The addresses a call's host candidates are bound on.

use std::net::{IpAddr, Ipv4Addr};

use if_addrs::IfOperStatus;

/// An IPv4 and an IPv6 address of each interface that is up, link-local
/// ones aside; the loopback alone where there is no other.
pub(super) fn interfaces() -> Vec<IpAddr> {
    let mut picked: Vec<(String, IpAddr)> = Vec::new();
    for interface in if_addrs::get_if_addrs().unwrap_or_default() {
        let ip = interface.ip();
        let down = matches!(
            interface.oper_status,
            IfOperStatus::Down | IfOperStatus::NotPresent | IfOperStatus::LowerLayerDown
        );
        if down || ip.is_loopback() || ip.is_unspecified() || link_local(ip) {
            continue;
        }
        let seen = picked
            .iter()
            .any(|(name, seen)| *name == interface.name && seen.is_ipv4() == ip.is_ipv4());
        if !seen {
            picked.push((interface.name, ip));
        }
    }
    if picked.is_empty() {
        return vec![IpAddr::V4(Ipv4Addr::LOCALHOST)];
    }
    picked.into_iter().map(|(_, ip)| ip).collect()
}

/// Whether `ip` reaches only its own link: no other side's candidate can
/// be paired with it without the scope it names.
fn link_local(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_link_local(),
        IpAddr::V6(v6) => v6.segments()[0] & 0xffc0 == 0xfe80,
    }
}

#[cfg(test)]
mod tests {
    use std::net::IpAddr;

    #[test]
    fn link_local_addresses_are_passed_over() {
        let local = |text: &str| super::link_local(text.parse::<IpAddr>().unwrap());
        assert!(local("169.254.3.4"));
        assert!(local("fe80::1"));
        assert!(!local("192.168.1.2"));
        assert!(!local("2001:db8::1"));
        assert!(!local("fd00::1"));
    }

    #[test]
    fn there_is_always_an_address() {
        let found = super::interfaces();
        assert!(!found.is_empty());
        assert!(found.iter().all(|ip| !super::link_local(*ip)));
    }
}
