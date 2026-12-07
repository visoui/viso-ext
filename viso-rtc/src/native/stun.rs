//! STUN Binding, by which a call asks a server the address the device's
//! network shows the world.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

const MAGIC: [u8; 4] = [0x21, 0x12, 0xa4, 0x42];
const BINDING_REQUEST: [u8; 2] = [0x00, 0x01];
const BINDING_SUCCESS: [u8; 2] = [0x01, 0x01];
const BINDING_ERROR: [u8; 2] = [0x01, 0x11];
const MAPPED_ADDRESS: u16 = 0x0001;
const XOR_MAPPED_ADDRESS: u16 = 0x0020;

/// A Binding request, with no attribute, for the transaction `id`.
pub(super) fn request(id: &[u8; 12]) -> [u8; 20] {
    let mut out = [0u8; 20];
    out[..2].copy_from_slice(&BINDING_REQUEST);
    out[4..8].copy_from_slice(&MAGIC);
    out[8..].copy_from_slice(id);
    out
}

/// Whether `bytes` answers the Binding request `id`, whatever the answer.
pub(super) fn answers(bytes: &[u8], id: &[u8; 12]) -> bool {
    bytes.len() >= 20
        && (bytes[..2] == BINDING_SUCCESS || bytes[..2] == BINDING_ERROR)
        && bytes[4..8] == MAGIC
        && bytes[8..20] == id[..]
}

/// The address a successful answer to `id` says the request came from;
/// `None` for an error, or one with no address. The answer's integrity is
/// not asked for: Binding takes no credentials.
pub(super) fn mapped(bytes: &[u8], id: &[u8; 12]) -> Option<SocketAddr> {
    if !answers(bytes, id) || bytes[..2] != BINDING_SUCCESS {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([bytes[2], bytes[3]]));
    let body = bytes.get(20..20 + len)?;
    let mut plain = None;
    let mut at = 0;
    while at + 4 <= body.len() {
        let kind = u16::from_be_bytes([body[at], body[at + 1]]);
        let size = usize::from(u16::from_be_bytes([body[at + 2], body[at + 3]]));
        let value = body.get(at + 4..at + 4 + size)?;
        match kind {
            XOR_MAPPED_ADDRESS => return address(value, Some(&bytes[4..20])),
            MAPPED_ADDRESS => plain = address(value, None),
            _ => {}
        }
        at += 4 + size.div_ceil(4) * 4;
    }
    plain
}

/// An address attribute's value, XORed with the magic cookie and the
/// transaction id where `xor` is them.
fn address(value: &[u8], xor: Option<&[u8]>) -> Option<SocketAddr> {
    let mask = |at: usize| xor.map_or(0, |key| key[at]);
    let port = u16::from_be_bytes([value.get(2)? ^ mask(0), value.get(3)? ^ mask(1)]);
    let ip = match value.get(1)? {
        0x01 => {
            let mut octets = [0u8; 4];
            for (i, octet) in octets.iter_mut().enumerate() {
                *octet = value.get(4 + i)? ^ mask(i);
            }
            IpAddr::V4(Ipv4Addr::from(octets))
        }
        0x02 => {
            let mut octets = [0u8; 16];
            for (i, octet) in octets.iter_mut().enumerate() {
                *octet = value.get(4 + i)? ^ mask(i);
            }
            IpAddr::V6(Ipv6Addr::from(octets))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    const ID: [u8; 12] = [
        0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae,
    ];

    /// RFC 5769's sample answer for IPv4, as written there.
    const V4: [u8; 80] = [
        0x01, 0x01, 0x00, 0x3c, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6,
        0x86, 0xfa, 0x87, 0xdf, 0xae, 0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74, 0x20, 0x76,
        0x65, 0x63, 0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1,
        0x12, 0xa6, 0x43, 0x00, 0x08, 0x00, 0x14, 0x2b, 0x91, 0xf5, 0x99, 0xfd, 0x9e, 0x90, 0xc3,
        0x8c, 0x74, 0x89, 0xf9, 0x2a, 0xf9, 0xba, 0x53, 0xf0, 0x6b, 0xe7, 0xd7, 0x80, 0x28, 0x00,
        0x04, 0xc0, 0x7d, 0x4c, 0x96,
    ];

    /// RFC 5769's sample answer for IPv6, its integrity left out: the
    /// address is what is read.
    fn v6() -> Vec<u8> {
        let mut answer = vec![
            0x01, 0x01, 0x00, 0x30, 0x21, 0x12, 0xa4, 0x42, 0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34,
            0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae, 0x80, 0x22, 0x00, 0x0b, 0x74, 0x65, 0x73, 0x74,
            0x20, 0x76, 0x65, 0x63, 0x74, 0x6f, 0x72, 0x20, 0x00, 0x20, 0x00, 0x14, 0x00, 0x02,
            0xa1, 0x47, 0x01, 0x13, 0xa9, 0xfa, 0xa5, 0xd3, 0xf1, 0x79, 0xbc, 0x25, 0xf4, 0xb5,
            0xbe, 0xd2, 0xb9, 0xd9,
        ];
        answer.extend_from_slice(&[0x80, 0x28, 0x00, 0x04, 0xc8, 0xfb, 0x0b, 0x4c]);
        answer
    }

    #[test]
    fn the_sample_answers_give_their_addresses() {
        assert!(super::answers(&V4, &ID));
        assert_eq!(
            super::mapped(&V4, &ID),
            Some("192.0.2.1:32853".parse().unwrap())
        );
        let expected: SocketAddr = "[2001:db8:1234:5678:11:2233:4455:6677]:32853"
            .parse()
            .unwrap();
        assert_eq!(super::mapped(&v6(), &ID), Some(expected));
    }

    #[test]
    fn other_answers_give_none() {
        let mut other = ID;
        other[0] ^= 1;
        assert!(!super::answers(&V4, &other));
        assert_eq!(super::mapped(&V4, &other), None);
        let mut error = V4;
        error[1] = 0x11;
        assert!(super::answers(&error, &ID));
        assert_eq!(super::mapped(&error, &ID), None);
        assert_eq!(super::mapped(&V4[..30], &ID), None);
    }

    #[test]
    fn a_request_is_a_bare_binding() {
        let request = super::request(&ID);
        assert_eq!(
            request[..8],
            [0x00, 0x01, 0x00, 0x00, 0x21, 0x12, 0xa4, 0x42]
        );
        assert_eq!(request[8..], ID);
    }
}
