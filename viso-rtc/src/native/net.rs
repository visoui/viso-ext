//! The network thread: every call's sockets and timers, on one thread for
//! the process.

use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Instant;

use mio::net::UdpSocket;
use mio::{Events, Interest, Poll, Registry, Token, Waker};

use super::Shared;
use crate::{Error, Result};

/// What wakes the thread for a call the app changed.
const WAKE: Token = Token(0);

/// The longest datagram taken whole.
const DATAGRAM: usize = 65_536;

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

/// Where a socket's datagrams go.
#[derive(Clone)]
struct Route {
    shared: Arc<Shared>,
    socket: Arc<UdpSocket>,
    addr: SocketAddr,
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
            if let Some(route) = route {
                drain(&route, &mut buf);
            }
        }
        next = net.tick(Instant::now(), &mut peers);
    }
}

/// Takes every datagram waiting on a socket: it is not told of them again
/// until another comes.
fn drain(route: &Route, buf: &mut [u8]) {
    let mut failures = 0;
    loop {
        match route.socket.recv_from(buf) {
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
                    socket: socket.socket.clone(),
                    addr: socket.addr,
                },
            );
        }
        calls
            .peers
            .push((shared.clone(), bound.iter().map(|b| b.token).collect()));
        drop(calls);
        let _ = self.waker.wake();
    }

    /// Runs each call's due timers, letting go of the calls that are done;
    /// answers when the next is due.
    fn tick(&self, now: Instant, peers: &mut Vec<Arc<Shared>>) -> Option<Instant> {
        peers.clear();
        peers.extend(self.lock().peers.iter().map(|(peer, _)| peer.clone()));
        let mut next: Option<Instant> = None;
        let mut done = false;
        for peer in peers.iter() {
            match peer.tick(now) {
                Some(at) => next = Some(next.map_or(at, |next| next.min(at))),
                None => done = true,
            }
        }
        if done {
            let mut calls = self.lock();
            let mut gone = Vec::new();
            calls.peers.retain(|(peer, tokens)| {
                let keep = !peer.is_done();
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
