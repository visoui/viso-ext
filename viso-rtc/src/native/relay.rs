//! A TURN allocation of a call's: an address on a server that relays
//! what comes to it to this device, and what this device sends through it
//! to the other side, for networks that let no other side reach the
//! device itself.

use std::collections::HashSet;
use std::io::{self, Write};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use mio::Token;
use mio::net::{TcpStream, UdpSocket};

use turn_client_proto::api::{
    Transmit, TurnClientApi, TurnConfig, TurnEvent, TurnPollRet, TurnRecvRet,
};
use turn_client_proto::tcp::TurnClientTcp;
use turn_client_proto::types::stun::message::IntegrityAlgorithm;
use turn_client_proto::types::transmit::DelayedTransmitBuild;
use turn_client_proto::types::{TransportType, TurnCredentials};
use turn_client_proto::udp::TurnClientUdp;

use super::tls::Tls;

turn_client_proto::impl_client!(Client, (Udp, TurnClientUdp), (Tcp, TurnClientTcp));

/// The longest message to or from a server the crate builds.
pub(super) const MESSAGE: usize = 2048;

/// Where the TURN client's clock starts: its instants are counted from it.
fn base() -> Instant {
    static BASE: OnceLock<Instant> = OnceLock::new();
    *BASE.get_or_init(Instant::now)
}

fn to_turn(at: Instant) -> turn_client_proto::stun::Instant {
    let nanos = at.saturating_duration_since(base()).as_nanos();
    turn_client_proto::stun::Instant::from_nanos(i64::try_from(nanos).unwrap_or(i64::MAX))
}

fn from_turn(at: turn_client_proto::stun::Instant) -> Instant {
    at.to_std(base())
}

/// The most a connection to a server holds unsent: past it, what is sent
/// is lost, as on a path with no room.
const BACKLOG: usize = 1 << 20;

/// A TCP connection to a relay's server, over TLS where it is reached
/// so.
pub(super) struct Link {
    pub(super) token: Token,
    stream: Arc<TcpStream>,
    /// What waits to be written, the connection being set up or full.
    out: Vec<u8>,
    connected: bool,
    tls: Option<Box<Tls>>,
    /// What last came opened, kept for its room.
    opened: Vec<u8>,
}

impl Link {
    pub(super) fn new(token: Token, stream: Arc<TcpStream>) -> Link {
        Link {
            token,
            stream,
            out: Vec::new(),
            connected: false,
            tls: None,
            opened: Vec::new(),
        }
    }

    /// The connection carries `tls`, whose first flight is in `out`.
    pub(super) fn sealed(token: Token, stream: Arc<TcpStream>, tls: Tls, out: Vec<u8>) -> Link {
        Link {
            out,
            tls: Some(Box::new(tls)),
            ..Link::new(token, stream)
        }
    }

    pub(super) fn is_sealed(&self) -> bool {
        self.tls.is_some()
    }

    /// Writes `bytes` whole after what waits, or none of them where the
    /// connection holds too much already.
    fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.out.len() + bytes.len() > BACKLOG {
            return Ok(());
        }
        match &mut self.tls {
            Some(tls) => tls.seal(bytes, &mut self.out)?,
            None => self.out.extend_from_slice(bytes),
        }
        self.flush()
    }

    /// Opens what came over TLS, `bytes`, answering what TLS answers it.
    /// Answers what the server sent, and whether it closed the connection.
    pub(super) fn open(&mut self, bytes: &[u8]) -> io::Result<(Vec<u8>, bool)> {
        let mut opened = std::mem::take(&mut self.opened);
        opened.clear();
        let closed = match &mut self.tls {
            Some(tls) => tls.open(bytes, &mut opened, &mut self.out)?,
            None => {
                opened.extend_from_slice(bytes);
                false
            }
        };
        self.flush()?;
        Ok((opened, closed))
    }

    /// Takes back the room of what [`open`](Link::open) answered.
    pub(super) fn give_back(&mut self, opened: Vec<u8>) {
        self.opened = opened;
    }

    /// Writes what waits, as far as the connection takes it.
    pub(super) fn flush(&mut self) -> io::Result<()> {
        if !self.connected {
            return Ok(());
        }
        while !self.out.is_empty() {
            match (&*self.stream).write(&self.out) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => {
                    self.out.drain(..n);
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    /// The connection can be written to: answers whether it is set up,
    /// failing where it could not be.
    pub(super) fn writable(&mut self) -> io::Result<bool> {
        if !self.connected {
            if let Some(error) = self.stream.take_error()? {
                return Err(error);
            }
            match self.stream.peer_addr() {
                Ok(_) => self.connected = true,
                Err(error) if error.kind() == io::ErrorKind::NotConnected => return Ok(false),
                Err(error) => return Err(error),
            }
        }
        self.flush()?;
        Ok(true)
    }
}

/// Sends `bytes` to a relay's server: over its connection where it has
/// one, else from `socket`.
fn to_server(
    link: &mut Option<Link>,
    failed: &mut bool,
    socket: Option<&UdpSocket>,
    bytes: &[u8],
    server: SocketAddr,
) {
    match link {
        Some(link) => {
            if let Err(error) = link.write(bytes) {
                log::debug!("viso-rtc: the connection to {server} failed: {error}");
                *failed = true;
            }
        }
        None => {
            if let Some(socket) = socket {
                // A datagram the socket has no room for is lost.
                let _ = socket.send_to(bytes, server);
            }
        }
    }
}

pub(super) struct Relay {
    client: Client,
    /// Where it was asked from: a host socket, or the connection to the
    /// server.
    pub(super) local: SocketAddr,
    pub(super) server: SocketAddr,
    pub(super) via: TransportType,
    /// The relayed address, once the server gave one.
    pub(super) relayed: Option<SocketAddr>,
    /// Whether it is over: allocated or failed.
    pub(super) settled: bool,
    /// Whether the server is gone or refused.
    pub(super) failed: bool,
    asked: HashSet<IpAddr>,
    bound: HashSet<SocketAddr>,
    /// The connection to the server, where it is reached over TCP.
    pub(super) link: Option<Link>,
}

impl std::fmt::Debug for Relay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Relay")
            .field("server", &self.server)
            .field("relayed", &self.relayed)
            .finish_non_exhaustive()
    }
}

impl Relay {
    /// Asks the server at `server` for an allocation from `local`, over
    /// `via`.
    pub(super) fn allocate(
        local: SocketAddr,
        server: SocketAddr,
        via: TransportType,
        username: &str,
        password: &str,
    ) -> Relay {
        let mut config = TurnConfig::new(TurnCredentials::new(username, password));
        // RFC 8489's servers may sign with SHA-256 alone.
        config.add_supported_integrity(IntegrityAlgorithm::Sha256);
        let client = match via {
            TransportType::Udp => Client::Udp(TurnClientUdp::allocate(local, server, config)),
            TransportType::Tcp => Client::Tcp(TurnClientTcp::allocate(local, server, config)),
        };
        Relay {
            client,
            local,
            server,
            via,
            relayed: None,
            settled: false,
            failed: false,
            asked: HashSet::new(),
            bound: HashSet::new(),
            link: None,
        }
    }

    /// Takes what came from the server: its answers, and the other side's
    /// data relayed, each given to `deliver` with the peer it came from.
    /// Answers whether it was the server's at all.
    pub(super) fn receive(
        &mut self,
        bytes: &[u8],
        now: Instant,
        mut deliver: impl FnMut(SocketAddr, &[u8]),
    ) -> bool {
        let transmit = Transmit::new(bytes, self.via, self.server, self.local);
        let taken = match self.client.recv(transmit, to_turn(now)) {
            TurnRecvRet::Ignored(_) => false,
            TurnRecvRet::Handled | TurnRecvRet::PeerIcmp { .. } => true,
            TurnRecvRet::PeerData(data) => {
                deliver(data.peer, data.data());
                true
            }
        };
        while let Some(data) = self.client.poll_recv(to_turn(now)) {
            deliver(data.peer, data.data());
        }
        taken
    }

    /// Sends `data` to `peer` through the relay: what to send the server
    /// is written into `out`, its length answered. Where the server takes
    /// nothing from `peer` yet, asks it to and answers nothing: what is
    /// sent before then is lost, as on a path not yet open.
    pub(super) fn send(
        &mut self,
        peer: SocketAddr,
        data: &[u8],
        out: &mut [u8],
        now: Instant,
    ) -> Option<usize> {
        let at = to_turn(now);
        if !self.client.have_permission(TransportType::Udp, peer.ip()) {
            if self.asked.insert(peer.ip())
                && let Err(error) = self
                    .client
                    .create_permission(TransportType::Udp, peer.ip(), at)
            {
                log::debug!(
                    "viso-rtc: no permission for {peer} on {}: {error}",
                    self.server
                );
                self.asked.remove(&peer.ip());
            }
            return None;
        }
        if self.bound.insert(peer) {
            let _ = self.client.bind_channel(TransportType::Udp, peer, at);
        }
        match self.client.send_to(TransportType::Udp, peer, data, at) {
            Ok(Some(build)) => {
                if build.data.len() > out.len() {
                    return None;
                }
                Some(build.write_into(out).data.len())
            }
            Ok(None) => None,
            Err(error) => {
                log::debug!("viso-rtc: relaying to {peer} failed: {error}");
                None
            }
        }
    }

    /// Asks the server to take what comes from `ip`, ahead of sending to
    /// it.
    pub(super) fn permit(&mut self, ip: IpAddr, now: Instant) {
        if self.relayed.is_none() || self.client.have_permission(TransportType::Udp, ip) {
            return;
        }
        if self.asked.insert(ip)
            && self
                .client
                .create_permission(TransportType::Udp, ip, to_turn(now))
                .is_err()
        {
            self.asked.remove(&ip);
        }
    }

    /// Runs the client's timers; answers when it next wants to be run, or
    /// `None` once it is closed.
    pub(super) fn poll(&mut self, now: Instant) -> Option<Instant> {
        match self.client.poll(to_turn(now)) {
            TurnPollRet::WaitUntil(at) => Some(from_turn(at)),
            TurnPollRet::Closed => {
                if !self.failed {
                    log::debug!("viso-rtc: the relay on {} closed", self.server);
                }
                self.failed = true;
                self.settled = true;
                None
            }
            // TCP allocations to peers are not asked for.
            TurnPollRet::AllocateTcpSocket { .. } | TurnPollRet::TcpClose { .. } => {
                Some(now + std::time::Duration::from_millis(50))
            }
        }
    }

    /// Sends the server what the client asks to, from `socket` where it is
    /// reached over UDP.
    pub(super) fn flush(&mut self, now: Instant, socket: Option<&UdpSocket>) {
        while let Some(transmit) = self.client.poll_transmit(to_turn(now)) {
            to_server(
                &mut self.link,
                &mut self.failed,
                socket,
                transmit.data.as_ref(),
                self.server,
            );
        }
        if self.failed {
            self.settled = true;
        }
    }

    /// Sends `bytes`, built by [`send`](Relay::send), to the server.
    pub(super) fn write(&mut self, bytes: &[u8], socket: Option<&UdpSocket>) {
        to_server(&mut self.link, &mut self.failed, socket, bytes, self.server);
        if self.failed {
            self.settled = true;
        }
    }

    /// The connection to the server is gone.
    pub(super) fn cut(&mut self) {
        self.failed = true;
        self.settled = true;
        self.link = None;
    }

    /// What happened with the server since last asked: an allocation made,
    /// for one, answered as the relayed address the first time.
    pub(super) fn events(&mut self) -> Option<SocketAddr> {
        let mut allocated = None;
        while let Some(event) = self.client.poll_event() {
            match event {
                TurnEvent::AllocationCreated(_, relayed) => {
                    if self.relayed.is_none() {
                        allocated = Some(relayed);
                    }
                    self.relayed.get_or_insert(relayed);
                    self.settled = true;
                }
                TurnEvent::AllocationCreateFailed(family) => {
                    log::debug!("viso-rtc: {} gave no {family:?} relay", self.server);
                    if self.relayed.is_none() {
                        self.failed = true;
                    }
                    self.settled = true;
                }
                TurnEvent::PermissionCreateFailed(_, ip) => {
                    self.asked.remove(&ip);
                }
                _ => {}
            }
        }
        allocated
    }

    /// Gives the allocation up on the server.
    pub(super) fn delete(&mut self, now: Instant) {
        let _ = self.client.delete(to_turn(now));
    }
}
