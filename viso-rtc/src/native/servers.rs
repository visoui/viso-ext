//! The ICE servers a call takes, their URLs parsed: STUN to learn the
//! address the device's network shows the world, TURN to relay through.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};

use crate::{Error, IceServer, Result};

/// How a TURN server is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Via {
    Udp,
    Tcp,
    Tls,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Server {
    Stun {
        host: String,
        port: u16,
    },
    Turn {
        host: String,
        port: u16,
        via: Via,
        username: String,
        password: String,
    },
}

impl Server {
    fn host(&self) -> (&str, u16) {
        match self {
            Server::Stun { host, port } | Server::Turn { host, port, .. } => (host, *port),
        }
    }

    /// Its addresses: the host's own where it is an IP, else what the
    /// system's resolver answers, which may take a while.
    pub(super) fn resolve(&self) -> Vec<SocketAddr> {
        let (host, port) = self.host();
        if let Ok(ip) = host.parse::<IpAddr>() {
            return vec![SocketAddr::new(ip, port)];
        }
        (host, port)
            .to_socket_addrs()
            .map(|found| found.collect())
            .unwrap_or_default()
    }

    /// Whether it is reached without asking the resolver.
    pub(super) fn is_literal(&self) -> bool {
        self.host().0.parse::<IpAddr>().is_ok()
    }
}

/// Every server's URLs, each a [`Server`].
pub(super) fn parse(servers: &[IceServer]) -> Result<Vec<Server>> {
    let mut parsed = Vec::new();
    for server in servers {
        for url in &server.urls {
            parsed.push(parse_url(url, server)?);
        }
    }
    Ok(parsed)
}

fn parse_url(url: &str, server: &IceServer) -> Result<Server> {
    let bad = |why: &str| Error::Server(format!("{url}: {why}"));
    let (scheme, rest) = url.split_once(':').ok_or_else(|| bad("no scheme"))?;
    let (address, query) = rest.split_once('?').unwrap_or((rest, ""));
    let transport = query
        .split('&')
        .find_map(|pair| pair.strip_prefix("transport="));
    let tls = match scheme.to_ascii_lowercase().as_str() {
        "stun" => false,
        "turn" => false,
        "turns" => true,
        "stuns" => return Err(bad("STUN over TLS is not carried")),
        _ => return Err(bad("not a stun:, turn: or turns: URL")),
    };
    let default_port = if tls { 5349 } else { 3478 };
    let (host, port) = if let Some(bracketed) = address.strip_prefix('[') {
        let (host, after) = bracketed
            .split_once(']')
            .ok_or_else(|| bad("an unclosed ["))?;
        let port = match after.strip_prefix(':') {
            Some(port) => port.parse().map_err(|_| bad("a bad port"))?,
            None if after.is_empty() => default_port,
            None => return Err(bad("text after the address")),
        };
        (host.to_owned(), port)
    } else {
        match address.rsplit_once(':') {
            Some((host, port)) => (
                host.to_owned(),
                port.parse().map_err(|_| bad("a bad port"))?,
            ),
            None => (address.to_owned(), default_port),
        }
    };
    if host.is_empty() {
        return Err(bad("no host"));
    }
    if scheme.eq_ignore_ascii_case("stun") {
        return Ok(Server::Stun { host, port });
    }
    let via = match (tls, transport.map(str::to_ascii_lowercase).as_deref()) {
        (false, None | Some("udp")) => Via::Udp,
        (false, Some("tcp")) => Via::Tcp,
        (true, None | Some("tcp")) => Via::Tls,
        (true, Some("udp")) => return Err(bad("TURN over DTLS is not carried")),
        _ => return Err(bad("an unknown transport")),
    };
    let (Some(username), Some(password)) = (&server.username, &server.credential) else {
        return Err(bad("a TURN server takes a username and credential"));
    };
    Ok(Server::Turn {
        host,
        port,
        via,
        username: username.clone(),
        password: password.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::{Server, Via, parse};
    use crate::IceServer;

    fn turn(host: &str, port: u16, via: Via) -> Server {
        Server::Turn {
            host: host.into(),
            port,
            via,
            username: "u".into(),
            password: "p".into(),
        }
    }

    #[test]
    fn urls_parse_as_the_rfcs_write_them() {
        let stun = |url: &str| parse(&[IceServer::new(url)]).unwrap().remove(0);
        assert_eq!(
            stun("stun:stun.example.com"),
            Server::Stun {
                host: "stun.example.com".into(),
                port: 3478
            }
        );
        assert_eq!(
            stun("stun:10.0.0.1:19302"),
            Server::Stun {
                host: "10.0.0.1".into(),
                port: 19302
            }
        );
        assert_eq!(
            stun("stun:[2001:db8::1]"),
            Server::Stun {
                host: "2001:db8::1".into(),
                port: 3478
            }
        );
        assert_eq!(
            stun("STUN:[::1]:9"),
            Server::Stun {
                host: "::1".into(),
                port: 9
            }
        );

        let with = |url: &str| {
            parse(&[IceServer::new(url).credentials("u", "p")])
                .unwrap()
                .remove(0)
        };
        assert_eq!(
            with("turn:t.example.com"),
            turn("t.example.com", 3478, Via::Udp)
        );
        assert_eq!(
            with("turn:t.example.com:80?transport=tcp"),
            turn("t.example.com", 80, Via::Tcp)
        );
        assert_eq!(
            with("turns:t.example.com"),
            turn("t.example.com", 5349, Via::Tls)
        );
        assert_eq!(
            with("turns:t.example.com:443?transport=tcp"),
            turn("t.example.com", 443, Via::Tls)
        );
    }

    #[test]
    fn what_is_not_carried_fails() {
        for url in [
            "stuns:s.example.com",
            "turns:t.example.com?transport=udp",
            "turn:t.example.com?transport=sctp",
            "http://s.example.com",
            "stun:",
            "stun:host:port",
            "stun:[::1",
        ] {
            let parsed = parse(&[IceServer::new(url).credentials("u", "p")]);
            assert!(parsed.is_err(), "{url}");
        }
        assert!(parse(&[IceServer::new("turn:t.example.com")]).is_err());
    }
}
