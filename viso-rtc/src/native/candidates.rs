//! A call's candidates: the addresses it is bound on, those its STUN
//! servers see them as, and the relays its TURN servers give it; and what
//! becomes of them as the device's networks change.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use mio::Token;
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Candidate, Input};
use turn_client_proto::types::TransportType;

use super::net::{Bound, Net};
use super::relay::{Link, Relay};
use super::servers::{Server, Via};
use super::tls::Tls;
use super::{Inner, Shared, Socket, Told, stun};
use crate::{IcePolicy, State};

/// How long a Binding request first waits for its answer, doubled each
/// time it is sent again.
const BINDING_WAIT: Duration = Duration::from_millis(300);

/// How many times a Binding request is sent before its server is given up
/// on.
const BINDING_SENDS: u32 = 4;

/// A Binding request to a STUN server, from one of the call's sockets.
pub(super) struct Binding {
    socket: SocketAddr,
    server: SocketAddr,
    id: [u8; 12],
    sends: u32,
    /// When it is next sent, or given up on.
    next: Instant,
    done: bool,
}

impl Binding {
    fn new(socket: SocketAddr, server: SocketAddr, now: Instant) -> Binding {
        Binding {
            socket,
            server,
            id: transaction(),
            sends: 0,
            next: now,
            done: false,
        }
    }
}

/// A transaction id no other request of the process's shares.
fn transaction() -> [u8; 12] {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let state = RandomState::new();
    let mut id = [0; 12];
    for (part, chunk) in id.chunks_mut(8).enumerate() {
        let mut hasher = state.build_hasher();
        hasher.write_u64(count);
        hasher.write_usize(part);
        chunk.copy_from_slice(&hasher.finish().to_le_bytes()[..chunk.len()]);
    }
    id
}

/// The addresses of the candidates in a description.
fn candidate_ips(sdp: &str) -> impl Iterator<Item = IpAddr> + '_ {
    sdp.lines()
        .filter_map(|line| line.trim().strip_prefix("a=candidate:"))
        .filter_map(|line| line.split_whitespace().nth(4)?.parse().ok())
}

impl Inner {
    /// Tells a candidate of this side's, or the end of them, held until
    /// this side made a description.
    fn announce(&mut self, told: Told) {
        match &mut self.held {
            Some(held) => held.push(told),
            None => self.tell(told),
        }
    }

    /// Has the stack take `candidate` as this side's, and tells it.
    fn add_local(&mut self, candidate: Candidate) {
        if let Some(added) = self.rtc.add_local_candidate(candidate) {
            let added = added.clone();
            self.announce(Told::Candidate(added.to_sdp_string()));
            self.locals.push(added);
        }
    }

    /// Gathers on the socket at `at`: its own address, and what the
    /// servers known so far give it.
    pub(super) fn gather_on(&mut self, at: usize, now: Instant) {
        let addr = self.sockets[at].addr;
        if self.policy == IcePolicy::All
            && let Ok(host) = Candidate::host(addr, "udp")
        {
            self.add_local(host);
        }
        self.ask_servers(at, now);
    }

    /// Asks the servers about the socket at `at`: a Binding request to each
    /// STUN server of its family, and a relay from each TURN server of its
    /// family that gave none yet.
    fn ask_servers(&mut self, at: usize, now: Instant) {
        let addr = self.sockets[at].addr;
        let family = |other: &SocketAddr| other.is_ipv4() == addr.is_ipv4();
        for (server, found) in &self.servers {
            match server {
                Server::Stun { .. } => {
                    if self.policy == IcePolicy::Relay {
                        continue;
                    }
                    for server in found.iter().filter(|s| family(s)) {
                        let asked = self
                            .bindings
                            .iter()
                            .any(|b| b.socket == addr && b.server == *server);
                        if !asked {
                            self.bindings.push(Binding::new(addr, *server, now));
                        }
                    }
                }
                Server::Turn {
                    host,
                    via,
                    username,
                    password,
                    ..
                } => {
                    let Some(server) = found.iter().find(|s| family(s)) else {
                        continue;
                    };
                    // One relay of each server's is enough: its address is
                    // IPv4 whichever family reaches the server.
                    let relayed = self
                        .relays
                        .iter()
                        .any(|r| !r.failed && found.contains(&r.server));
                    if relayed {
                        continue;
                    }
                    match via {
                        Via::Udp => self.relays.push(Relay::allocate(
                            addr,
                            *server,
                            TransportType::Udp,
                            username,
                            password,
                        )),
                        Via::Tcp | Via::Tls => {
                            let mut first = Vec::new();
                            let tls = match via {
                                Via::Tls => match Tls::new(host, &mut first) {
                                    Ok(tls) => Some(tls),
                                    // The server's other URLs serve.
                                    Err(error) => {
                                        log::warn!(
                                            "viso-rtc: no TLS to the TURN server {host}: {error}"
                                        );
                                        continue;
                                    }
                                },
                                _ => None,
                            };
                            let Some((token, stream)) = self.connect(*server) else {
                                continue;
                            };
                            let local = stream
                                .local_addr()
                                .unwrap_or_else(|_| SocketAddr::new(addr.ip(), 0));
                            let mut relay = Relay::allocate(
                                local,
                                *server,
                                TransportType::Tcp,
                                username,
                                password,
                            );
                            relay.link = Some(match tls {
                                Some(tls) => Link::sealed(token, stream, tls, first),
                                None => Link::new(token, stream),
                            });
                            self.relays.push(relay);
                        }
                    }
                }
            }
        }
    }

    /// The servers' addresses are known: each socket asks them.
    pub(super) fn resolved(&mut self, found: Vec<(Server, Vec<SocketAddr>)>, now: Instant) {
        if !self.resolving {
            return;
        }
        self.resolving = false;
        if found.iter().any(|(_, addrs)| addrs.is_empty()) {
            log::debug!("viso-rtc: an ICE server's name was not found");
        }
        self.servers = found;
        if self.rtc.is_alive() && self.state != State::Closed {
            for at in 0..self.sockets.len() {
                self.ask_servers(at, now);
            }
        }
        self.settle();
    }

    /// Tells the end of candidates once all that was asked is answered or
    /// given up on.
    pub(super) fn settle(&mut self) {
        let waiting = self.resolving
            || self.bindings.iter().any(|b| !b.done)
            || self.relays.iter().any(|r| !r.settled);
        if !self.gathered && !waiting {
            self.gathered = true;
            self.announce(Told::CandidatesDone);
        }
    }

    /// Runs the servers' timers: Binding requests sent, sent again or given
    /// up on, and the relays' own. Answers when they are next due.
    pub(super) fn run_servers(&mut self, now: Instant) -> Option<Instant> {
        let mut next: Option<Instant> = None;
        let mut soonest = |at: Instant| next = Some(next.map_or(at, |next| next.min(at)));
        let Inner {
            bindings, sockets, ..
        } = self;
        for binding in bindings.iter_mut().filter(|b| !b.done) {
            if binding.next <= now {
                if binding.sends == BINDING_SENDS {
                    binding.done = true;
                    continue;
                }
                if let Some(socket) = sockets.iter().find(|s| s.addr == binding.socket) {
                    let _ = socket
                        .udp
                        .send_to(&stun::request(&binding.id), binding.server);
                }
                binding.next = now + BINDING_WAIT * (1 << binding.sends);
                binding.sends += 1;
            }
            soonest(binding.next);
        }
        for at in 0..self.relays.len() {
            if let Some(due) = self.relays[at].poll(now) {
                soonest(due);
            }
            self.flush_relay(at, now);
            self.relay_events(at, now);
        }
        self.settle();
        next
    }

    /// Sends what the relay at `at` asks to send its server.
    fn flush_relay(&mut self, at: usize, now: Instant) {
        let Inner {
            relays, sockets, ..
        } = self;
        let relay = &mut relays[at];
        let socket = sockets.iter().find(|s| s.addr == relay.local);
        relay.flush(now, socket.map(|s| &*s.udp));
        self.reap();
    }

    /// Lets go of the candidates of the relays that failed.
    fn reap(&mut self) {
        for at in 0..self.relays.len() {
            if !self.relays[at].failed {
                continue;
            }
            let Some(relayed) = self.relays[at].relayed.take() else {
                continue;
            };
            let (lost, kept) = std::mem::take(&mut self.locals)
                .into_iter()
                .partition::<Vec<_>, _>(|c| c.addr() == relayed);
            self.locals = kept;
            for candidate in &lost {
                self.rtc.direct_api().invalidate_candidate(candidate);
            }
        }
    }

    /// Connects to `server`, for a relay reached over TCP.
    fn connect(&self, server: SocketAddr) -> Option<(Token, std::sync::Arc<mio::net::TcpStream>)> {
        let me = self.me.upgrade()?;
        let net = super::net::net().ok()?;
        match net.connect(&me, server) {
            Ok(link) => Some(link),
            Err(error) => {
                log::debug!("viso-rtc: connecting to {server} failed: {error}");
                None
            }
        }
    }

    /// Takes what happened on the relay at `at`: an allocation made is a
    /// candidate, and the other side's addresses known so far are
    /// permitted on it.
    fn relay_events(&mut self, at: usize, now: Instant) {
        let Some(relayed) = self.relays[at].events() else {
            return;
        };
        let local = self.relays[at].local;
        if let Ok(candidate) = Candidate::relayed(relayed, local, "udp") {
            self.add_local(candidate);
        }
        for ip in &self.remotes {
            self.relays[at].permit(*ip, now);
        }
        self.flush_relay(at, now);
    }

    /// The other side has an address at `ip`: the relays are asked to take
    /// what comes from it.
    pub(super) fn remote_at(&mut self, ip: IpAddr, now: Instant) {
        if self.remotes.contains(&ip) {
            return;
        }
        self.remotes.push(ip);
        for at in 0..self.relays.len() {
            self.relays[at].permit(ip, now);
            self.flush_relay(at, now);
        }
    }

    /// The other side's description named its candidates' addresses.
    pub(super) fn remotes_in(&mut self, sdp: &str, now: Instant) {
        for ip in candidate_ips(sdp) {
            self.remote_at(ip, now);
        }
        let lines = sdp
            .lines()
            .filter_map(|line| line.trim().strip_prefix("a="))
            .filter(|line| line.starts_with("candidate:"));
        for line in lines {
            if let Ok(candidate) = Candidate::from_sdp_string(line) {
                self.reports.remote(&candidate);
            }
        }
    }

    /// Takes what came from the server of the relay at `at`, the other
    /// side's data it relayed given to the stack; answers whether it was
    /// the server's.
    fn relay_receive(&mut self, at: usize, bytes: &[u8], now: Instant) -> bool {
        let Inner { relays, rtc, .. } = self;
        let relay = &mut relays[at];
        let relayed = relay.relayed;
        let mut heard = false;
        let taken = relay.receive(bytes, now, |peer, data| {
            let Some(relayed) = relayed else {
                return;
            };
            if let Ok(receive) = Receive::new(Protocol::Udp, peer, relayed, data) {
                heard = true;
                if let Err(error) = rtc.handle_input(Input::Receive(now, receive)) {
                    log::debug!("viso-rtc: a relayed datagram from {peer} was refused: {error}");
                }
            }
        });
        if heard {
            self.heard(now);
        }
        self.flush_relay(at, now);
        self.relay_events(at, now);
        self.settle();
        taken
    }

    /// A datagram came from `from` on the socket bound at `local`: a relay's
    /// server's, a STUN server's answer, or the other side's.
    pub(super) fn receive(
        &mut self,
        from: SocketAddr,
        local: SocketAddr,
        bytes: &[u8],
        now: Instant,
    ) {
        if let Some(at) = self
            .relays
            .iter()
            .position(|r| r.server == from && r.local == local)
            && self.relay_receive(at, bytes, now)
        {
            return;
        }
        if let Some(binding) = self
            .bindings
            .iter_mut()
            .find(|b| b.socket == local && b.server == from && stun::answers(bytes, &b.id))
        {
            if binding.done {
                return;
            }
            binding.done = true;
            let mapped = stun::mapped(bytes, &binding.id);
            // An address the world sees as the socket's own adds nothing.
            if let Some(mapped) = mapped
                && mapped != local
                && let Ok(reflexive) = Candidate::server_reflexive(mapped, local, "udp")
            {
                self.add_local(reflexive);
            }
            self.settle();
            return;
        }
        let Ok(receive) = Receive::new(Protocol::Udp, from, local, bytes) else {
            return;
        };
        self.heard(now);
        if let Err(error) = self.rtc.handle_input(Input::Receive(now, receive)) {
            log::debug!("viso-rtc: a datagram from {from} was refused: {error}");
        }
    }

    /// Sends what the stack asks: from a socket of the call's, or through
    /// the relay whose address it is from.
    pub(super) fn transmit(&mut self, transmit: &Transmit) {
        if let Some(socket) = self.sockets.iter().find(|s| s.addr == transmit.source) {
            // A datagram the socket has no room for is lost, as on the path.
            let _ = socket.udp.send_to(&transmit.contents, transmit.destination);
            return;
        }
        let Some(at) = self
            .relays
            .iter()
            .position(|r| r.relayed == Some(transmit.source))
        else {
            return;
        };
        let now = Instant::now();
        let Inner {
            relays,
            sockets,
            scratch,
            ..
        } = self;
        let relay = &mut relays[at];
        if let Some(len) = relay.send(transmit.destination, &transmit.contents, scratch, now) {
            let socket = sockets.iter().find(|s| s.addr == relay.local);
            relay.write(&scratch[..len], socket.map(|s| &*s.udp));
        }
        self.flush_relay(at, now);
    }

    /// The call is done: its relays are given up on their servers, and its
    /// sockets let go.
    pub(super) fn let_go(&mut self, now: Instant) {
        for at in 0..self.relays.len() {
            self.relays[at].delete(now);
            self.flush_relay(at, now);
        }
        self.relays.clear();
        self.bindings.clear();
        self.sockets.clear();
    }

    /// Bytes came over TLS from the server of the relay at `at`: what they
    /// open to is taken as the server's.
    fn opened(&mut self, at: usize, bytes: &[u8], now: Instant) {
        let Some(link) = &mut self.relays[at].link else {
            return;
        };
        match link.open(bytes) {
            Ok((opened, closed)) => {
                if !opened.is_empty() {
                    self.relay_receive(at, &opened, now);
                }
                if let Some(link) = &mut self.relays[at].link {
                    link.give_back(opened);
                }
                if closed {
                    log::debug!("viso-rtc: {} closed its connection", self.relays[at].server);
                    self.relays[at].cut();
                    self.reap();
                }
            }
            Err(error) => {
                log::warn!(
                    "viso-rtc: TLS to the TURN server at {} failed: {error}",
                    self.relays[at].server
                );
                self.relays[at].cut();
                self.reap();
            }
        }
    }

    /// The relay whose connection is at `token`.
    fn link_at(&self, token: Token) -> Option<usize> {
        self.relays
            .iter()
            .position(|r| r.link.as_ref().is_some_and(|l| l.token == token))
    }

    /// Asks for an offer that restarts ICE, where a call was negotiated.
    pub(super) fn ask_restart(&mut self) {
        if self.restart || !self.negotiated || self.state == State::Closed {
            return;
        }
        self.restart = true;
        self.tell(Told::NegotiationNeeded);
    }

    /// The socket at `addr` is gone with its interface: its candidates are
    /// let go of, and its relays and requests with them. Answers its token.
    fn lose(&mut self, addr: SocketAddr) -> Option<Token> {
        let (lost, kept) = std::mem::take(&mut self.locals)
            .into_iter()
            .partition::<Vec<_>, _>(|c| c.local() == addr);
        self.locals = kept;
        for candidate in &lost {
            self.rtc.direct_api().invalidate_candidate(candidate);
        }
        // A relay asked from the socket goes with it, as does one connected
        // over the interface.
        for relay in &mut self.relays {
            let tcp = relay.link.is_some() && relay.local.ip() == addr.ip();
            if relay.local == addr || tcp {
                relay.cut();
            }
        }
        self.reap();
        self.relays.retain(|r| !r.failed);
        self.bindings.retain(|b| b.socket != addr);
        let at = self.sockets.iter().position(|s| s.addr == addr)?;
        Some(self.sockets.remove(at).token)
    }
}

impl Shared {
    /// The connection at `token` to a relay's server can be written to.
    pub(super) fn writable(&self, token: Token) {
        self.act(|inner| {
            let now = Instant::now();
            let Some(at) = inner.link_at(token) else {
                return;
            };
            let relay = &mut inner.relays[at];
            if let Some(link) = &mut relay.link
                && let Err(error) = link.writable()
            {
                log::debug!(
                    "viso-rtc: the connection to {} failed: {error}",
                    relay.server
                );
                relay.cut();
            }
            inner.flush_relay(at, now);
            inner.settle();
        });
    }

    /// Bytes came on the connection at `token` to a relay's server; `None`
    /// where it closed.
    pub(super) fn streamed(&self, token: Token, bytes: Option<&[u8]>) {
        self.act(|inner| {
            let now = Instant::now();
            let Some(at) = inner.link_at(token) else {
                return;
            };
            match bytes {
                Some(bytes) if inner.relays[at].link.as_ref().is_some_and(Link::is_sealed) => {
                    inner.opened(at, bytes, now);
                }
                Some(bytes) => {
                    inner.relay_receive(at, bytes, now);
                }
                None => {
                    log::debug!(
                        "viso-rtc: {} closed its connection",
                        inner.relays[at].server
                    );
                    inner.relays[at].cut();
                    inner.reap();
                }
            }
            inner.settle();
        });
    }

    /// The device's addresses are now `ips`: the sockets on those gone are
    /// let go of with their candidates, new ones are bound and gathered on,
    /// and the side that offered restarts ICE. Answers the sockets bound,
    /// and the tokens of those let go of.
    pub(super) fn interfaces(&self, ips: &[IpAddr], net: &Net) -> (Vec<Bound>, Vec<Token>) {
        let mut bound = Vec::new();
        let mut gone = Vec::new();
        let wake = {
            let mut inner = self.lock();
            let now = Instant::now();
            if !inner.rtc.is_alive() || inner.state == State::Closed {
                return (bound, gone);
            }
            let lost: Vec<SocketAddr> = inner
                .sockets
                .iter()
                .map(|s| s.addr)
                .filter(|addr| !ips.contains(&addr.ip()))
                .collect();
            let new: Vec<IpAddr> = ips
                .iter()
                .copied()
                .filter(|ip| !inner.sockets.iter().any(|s| s.addr.ip() == *ip))
                .collect();
            if lost.is_empty() && new.is_empty() {
                return (bound, gone);
            }
            log::debug!("viso-rtc: the networks changed: {lost:?} gone, {new:?} new");
            gone.extend(lost.into_iter().filter_map(|addr| inner.lose(addr)));
            let first = inner.sockets.len();
            for ip in new {
                match net.bind(ip) {
                    Ok(socket) => {
                        inner.sockets.push(Socket {
                            addr: socket.addr,
                            udp: socket.socket.clone(),
                            token: socket.token,
                        });
                        bound.push(socket);
                    }
                    Err(error) => log::debug!("viso-rtc: binding {ip} failed: {error}"),
                }
            }
            inner.gathered = false;
            inner.relays.retain(|r| !r.failed);
            for at in 0..inner.sockets.len() {
                if at >= first {
                    inner.gather_on(at, now);
                } else {
                    // A relay lost with its socket is asked for again from
                    // another.
                    inner.ask_servers(at, now);
                }
            }
            inner.settle();
            if inner.offerer {
                inner.ask_restart();
            }
            inner.drive();
            inner.after()
        };
        wake.run();
        (bound, gone)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn transactions_differ() {
        let ids: std::collections::HashSet<[u8; 12]> =
            (0..1000).map(|_| super::transaction()).collect();
        assert_eq!(ids.len(), 1000);
    }

    #[test]
    fn candidates_are_found_in_a_description() {
        let sdp = "v=0\r\na=candidate:1 1 udp 2130706431 192.168.1.2 5000 typ host\r\n\
                   a=candidate:2 1 udp 1694498815 2001:db8::1 6000 typ srflx raddr 0.0.0.0 rport 0\r\n\
                   a=candidate:3 1 udp 1 host.local 7000 typ host\r\n";
        let ips: Vec<_> = super::candidate_ips(sdp).collect();
        assert_eq!(
            ips,
            [
                "192.168.1.2".parse::<std::net::IpAddr>().unwrap(),
                "2001:db8::1".parse().unwrap()
            ]
        );
    }
}
