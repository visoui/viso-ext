//! The network thread: every call's sockets and timers, on one thread for
//! the process.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use mio::net::{TcpStream, UdpSocket};
use mio::{Events, Interest, Poll, Registry, Token, Waker};

use super::Shared;
use crate::{Error, Result};

/// What wakes the thread for a call the app changed.
const WAKE: Token = Token(0);

/// The longest datagram taken whole.
const DATAGRAM: usize = 65_536;

/// How often the device's networks are looked at while there are calls.
const SCAN: Duration = Duration::from_secs(2);

/// Whether the networks are to be looked at again at once.
static RESCAN: AtomicBool = AtomicBool::new(false);

static NET: OnceLock<std::result::Result<Net, String>> = OnceLock::new();

/// The thread's side the calls reach: where sockets are registered, and
/// what wakes it.
pub(super) struct Net {
    registry: Registry,
    waker: Waker,
    calls: Mutex<Calls>,
    next: AtomicUsize,
}

#[derive(Default)]
struct Calls {
    /// Each call the thread drives, with its sockets' tokens.
    peers: Vec<(Arc<Shared>, Vec<Token>)>,
    routes: HashMap<Token, Route>,
}

/// Where what a socket reads goes.
#[derive(Clone)]
struct Route {
    shared: Arc<Shared>,
    wire: Wire,
    addr: SocketAddr,
}

#[derive(Clone)]
enum Wire {
    Udp(Arc<UdpSocket>),
    /// A connection to a relay's server.
    Tcp(Arc<TcpStream>),
}

impl Calls {
    /// Has the thread drive `shared`, reading `tokens` for it as well.
    fn adopt(&mut self, shared: &Arc<Shared>, tokens: impl IntoIterator<Item = Token>) {
        match self
            .peers
            .iter_mut()
            .find(|(peer, _)| Arc::ptr_eq(peer, shared))
        {
            Some((_, known)) => known.extend(tokens),
            None => self
                .peers
                .push((shared.clone(), tokens.into_iter().collect())),
        }
    }
}

/// A socket bound for a call, registered with the thread.
pub(super) struct Bound {
    pub(super) token: Token,
    pub(super) socket: Arc<UdpSocket>,
    pub(super) addr: SocketAddr,
}

/// The network thread, started on first use.
pub(super) fn net() -> Result<&'static Net> {
    NET.get_or_init(start)
        .as_ref()
        .map_err(|why| Error::Network(why.clone()))
}

/// Wakes the thread to look at the calls' timers again.
pub(super) fn nudge() {
    if let Some(Ok(net)) = NET.get() {
        let _ = net.waker.wake();
    }
}

/// Has the thread look at the device's networks again at once.
pub(super) fn rescan() {
    RESCAN.store(true, Ordering::Relaxed);
    nudge();
}

fn start() -> std::result::Result<Net, String> {
    let poll = Poll::new().map_err(|e| e.to_string())?;
    let registry = poll.registry().try_clone().map_err(|e| e.to_string())?;
    let waker = Waker::new(poll.registry(), WAKE).map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("viso-rtc-net".into())
        .spawn(move || {
            if let Ok(net) = NET.wait() {
                run(poll, net);
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Net {
        registry,
        waker,
        calls: Mutex::default(),
        next: AtomicUsize::new(1),
    })
}

fn run(mut poll: Poll, net: &'static Net) {
    let mut events = Events::with_capacity(64);
    let mut buf = vec![0u8; DATAGRAM];
    let mut peers = Vec::new();
    let mut next: Option<Instant> = None;
    let mut scanned = Instant::now();
    loop {
        let wait = next.map(|at| at.saturating_duration_since(Instant::now()));
        if let Err(error) = poll.poll(&mut events, wait)
            && error.kind() != io::ErrorKind::Interrupted
        {
            log::warn!("viso-rtc: the network thread's poll failed: {error}");
        }
        for event in events.iter() {
            if event.token() == WAKE {
                continue;
            }
            let route = net.lock().routes.get(&event.token()).cloned();
            let Some(route) = route else {
                continue;
            };
            match &route.wire {
                Wire::Udp(socket) => drain(&route, socket, &mut buf),
                Wire::Tcp(stream) => {
                    if event.is_writable() {
                        route.shared.writable(event.token());
                    }
                    if event.is_readable() || event.is_read_closed() || event.is_error() {
                        read(&route, event.token(), stream, &mut buf);
                    }
                }
            }
        }
        let now = Instant::now();
        if now >= scanned + SCAN || RESCAN.swap(false, Ordering::Relaxed) {
            scanned = now;
            net.scan(&mut peers);
        }
        // The networks are looked at again while there are calls.
        next = net
            .tick(Instant::now(), &mut peers)
            .map(|at| at.min(scanned + SCAN));
    }
}

/// Takes every datagram waiting on a socket: it is not told of them again
/// until another comes.
fn drain(route: &Route, socket: &UdpSocket, buf: &mut [u8]) {
    let mut failures = 0;
    loop {
        match socket.recv_from(buf) {
            Ok((n, from)) => route.shared.receive(from, route.addr, &buf[..n]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
            // An earlier datagram's port was closed, or a signal came.
            Err(error) => {
                failures += 1;
                if failures > 16 {
                    log::debug!("viso-rtc: reading {} failed: {error}", route.addr);
                    break;
                }
            }
        }
    }
}

/// Takes all a connection has to read, telling the call where it closed.
fn read(route: &Route, token: Token, stream: &TcpStream, buf: &mut [u8]) {
    loop {
        match io::Read::read(&mut &*stream, buf) {
            Ok(0) => return route.shared.streamed(token, None),
            Ok(n) => route.shared.streamed(token, Some(&buf[..n])),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                log::debug!("viso-rtc: reading {} failed: {error}", route.addr);
                return route.shared.streamed(token, None);
            }
        }
    }
}

impl Net {
    fn lock(&self) -> MutexGuard<'_, Calls> {
        self.calls.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A UDP socket on `ip`, at a port the system picks, registered for
    /// what it reads.
    pub(super) fn bind(&self, ip: IpAddr) -> io::Result<Bound> {
        let socket = std::net::UdpSocket::bind(SocketAddr::new(ip, 0))?;
        socket.set_nonblocking(true)?;
        let mut socket = UdpSocket::from_std(socket);
        let addr = socket.local_addr()?;
        let token = Token(self.next.fetch_add(1, Ordering::Relaxed));
        self.registry
            .register(&mut socket, token, Interest::READABLE)?;
        Ok(Bound {
            token,
            socket: Arc::new(socket),
            addr,
        })
    }

    /// Drives `shared` from now on, reading its sockets.
    pub(super) fn add(&self, shared: &Arc<Shared>, bound: &[Bound]) {
        let mut calls = self.lock();
        for socket in bound {
            calls.routes.insert(
                socket.token,
                Route {
                    shared: shared.clone(),
                    wire: Wire::Udp(socket.socket.clone()),
                    addr: socket.addr,
                },
            );
        }
        calls.adopt(shared, bound.iter().map(|b| b.token));
        drop(calls);
        let _ = self.waker.wake();
    }

    /// A connection to `server` for `shared`, being set up: the call is
    /// told once it can be written to, and of what it reads.
    pub(super) fn connect(
        &self,
        shared: &Arc<Shared>,
        server: SocketAddr,
    ) -> io::Result<(Token, Arc<TcpStream>)> {
        let mut stream = TcpStream::connect(server)?;
        let token = Token(self.next.fetch_add(1, Ordering::Relaxed));
        self.registry
            .register(&mut stream, token, Interest::READABLE | Interest::WRITABLE)?;
        // The relay's messages are small and each is wanted at once.
        let _ = stream.set_nodelay(true);
        let stream = Arc::new(stream);
        let mut calls = self.lock();
        calls.routes.insert(
            token,
            Route {
                shared: shared.clone(),
                wire: Wire::Tcp(stream.clone()),
                addr: server,
            },
        );
        calls.adopt(shared, [token]);
        drop(calls);
        let _ = self.waker.wake();
        Ok((token, stream))
    }

    /// Has each call bind on the device's addresses as they now are,
    /// reading the sockets it bound from now on and letting go of the ones
    /// it lost.
    fn scan(&self, peers: &mut Vec<Arc<Shared>>) {
        peers.clear();
        peers.extend(self.lock().peers.iter().map(|(peer, _)| peer.clone()));
        if peers.is_empty() {
            return;
        }
        let ips = super::gather::interfaces();
        for peer in peers.iter() {
            let (bound, gone) = peer.interfaces(&ips, self);
            if bound.is_empty() && gone.is_empty() {
                continue;
            }
            let mut calls = self.lock();
            for token in &gone {
                calls.routes.remove(token);
            }
            for socket in &bound {
                calls.routes.insert(
                    socket.token,
                    Route {
                        shared: peer.clone(),
                        wire: Wire::Udp(socket.socket.clone()),
                        addr: socket.addr,
                    },
                );
            }
            if let Some((_, tokens)) = calls.peers.iter_mut().find(|(p, _)| Arc::ptr_eq(p, peer)) {
                tokens.retain(|t| !gone.contains(t));
                tokens.extend(bound.iter().map(|b| b.token));
            }
        }
        peers.clear();
    }

    /// Runs each call's due timers, letting go of the calls that are done;
    /// answers when the next is due.
    fn tick(&self, now: Instant, peers: &mut Vec<Arc<Shared>>) -> Option<Instant> {
        peers.clear();
        peers.extend(self.lock().peers.iter().map(|(peer, _)| peer.clone()));
        let mut next: Option<Instant> = None;
        let mut done = Vec::new();
        for peer in peers.iter() {
            match peer.tick(now) {
                Some(at) => next = Some(next.map_or(at, |next| next.min(at))),
                None => done.push(peer.clone()),
            }
        }
        // The calls' own locks are not taken with this one held: a call
        // connecting takes this one with its own.
        if !done.is_empty() {
            let mut calls = self.lock();
            let mut gone = Vec::new();
            calls.peers.retain(|(peer, tokens)| {
                let keep = !done.iter().any(|d| Arc::ptr_eq(d, peer));
                if !keep {
                    gone.extend_from_slice(tokens);
                }
                keep
            });
            for token in gone {
                calls.routes.remove(&token);
            }
        }
        peers.clear();
        next
    }
}
