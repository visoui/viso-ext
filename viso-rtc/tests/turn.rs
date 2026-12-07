//! Calls with ICE servers of the test's own: a TURN server relaying, a
//! STUN server that answers, one that never does. The calls bind on the
//! loopback alone, as do the servers.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use common::{Call, wait};
use hmac::digest::KeyInit;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use turn::auth::{AuthHandler, generate_auth_key, generate_auth_key_algorithm};
use turn::relay::relay_static::RelayAddressGeneratorStatic;
use turn::server::Server;
use turn::server::config::{ConnConfig, ServerConfig};
use viso_rtc::{
    CandidateKind, Config, Event, IcePolicy, IceServer, Message, Path, Peer, Quality, State,
};

const USER: &str = "viso";
const PASSWORD: &str = "relay-me";
const REALM: &str = "viso.test";

/// Where an answering STUN server says the calls are seen from.
const SEEN: &str = "203.0.113.7:4242";

fn on_loopback() {
    viso_rtc::testing::set_interfaces(Some(vec![IpAddr::V4(Ipv4Addr::LOCALHOST)]));
}

struct Auth;

// The server lists SHA-256 first: where a request names the password
// algorithm, it signs its answer with SHA-256 whichever the request was
// signed with, and the client checks the answer as signed like its
// request.
impl AuthHandler for Auth {
    fn password_algorithms(&self) -> Vec<u16> {
        vec![2, 1]
    }

    fn auth_handle_algorithm(
        &self,
        username: &str,
        realm: &str,
        _from: SocketAddr,
        algorithm: u16,
    ) -> Result<Vec<u8>, turn::Error> {
        if username == USER {
            generate_auth_key_algorithm(username, realm, PASSWORD, algorithm)
        } else {
            Err(turn::Error::ErrFakeErr)
        }
    }

    fn auth_handle(
        &self,
        username: &str,
        realm: &str,
        _from: SocketAddr,
    ) -> Result<Vec<u8>, turn::Error> {
        if username == USER {
            Ok(generate_auth_key(username, realm, PASSWORD))
        } else {
            Err(turn::Error::ErrFakeErr)
        }
    }
}

/// A TURN server on the loopback, on a runtime of its own.
struct Turn {
    runtime: tokio::runtime::Runtime,
    server: Option<Server>,
    addr: SocketAddr,
}

impl Turn {
    fn start() -> Turn {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .unwrap();
        let (server, addr) = runtime.block_on(async {
            let conn = Arc::new(tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap());
            let addr = conn.local_addr().unwrap();
            let server = Server::new(ServerConfig {
                conn_configs: vec![ConnConfig {
                    conn,
                    relay_addr_generator: Box::new(RelayAddressGeneratorStatic {
                        relay_address: IpAddr::V4(Ipv4Addr::LOCALHOST),
                        address: "127.0.0.1".into(),
                        net: Arc::new(webrtc_util::vnet::net::Net::new(None)),
                    }),
                }],
                realm: REALM.into(),
                auth_handler: Arc::new(Auth),
                channel_bind_timeout: Duration::from_secs(600),
                alloc_close_notify: None,
            })
            .await
            .unwrap();
            (server, addr)
        });
        Turn {
            runtime,
            server: Some(server),
            addr,
        }
    }

    fn ice_server(&self) -> IceServer {
        IceServer::new(format!("turn:{}", self.addr)).credentials(USER, PASSWORD)
    }

    fn stop(&mut self) {
        if let Some(server) = self.server.take() {
            self.runtime.block_on(server.close()).unwrap();
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.stop();
    }
}

/// A STUN server that answers each Binding request with [`SEEN`].
fn stun_server() -> SocketAddr {
    let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    let addr = socket.local_addr().unwrap();
    let SocketAddr::V4(seen) = SEEN.parse().unwrap() else {
        unreachable!()
    };
    std::thread::spawn(move || {
        let mut buf = [0u8; 1500];
        while let Ok((n, from)) = socket.recv_from(&mut buf) {
            if n < 20 || buf[..2] != [0, 1] {
                continue;
            }
            let mut answer = vec![0x01, 0x01, 0, 12];
            answer.extend_from_slice(&buf[4..20]);
            let port = seen.port() ^ 0x2112;
            let ip = u32::from(*seen.ip()) ^ 0x2112_a442;
            answer.extend_from_slice(&[0, 0x20, 0, 8, 0, 1]);
            answer.extend_from_slice(&port.to_be_bytes());
            answer.extend_from_slice(&ip.to_be_bytes());
            let _ = socket.send_to(&answer, from);
        }
    });
    addr
}

/// A TURN server over TCP: each connection's messages passed to `server`
/// as datagrams, and its datagrams back as messages, padded as TCP has
/// them.
fn over_tcp(server: SocketAddr) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let udp = UdpSocket::bind("127.0.0.1:0").unwrap();
            udp.connect(server).unwrap();
            let (udp_out, mut tcp_out) = (udp.try_clone().unwrap(), stream.try_clone().unwrap());
            std::thread::spawn(move || {
                let mut buf = [0u8; 2048];
                while let Ok(n) = udp_out.recv(&mut buf) {
                    let mut message = buf[..n].to_vec();
                    if message[0] & 0xc0 == 0x40 {
                        message.resize(n.next_multiple_of(4), 0);
                    }
                    if tcp_out.write_all(&message).is_err() {
                        break;
                    }
                }
            });
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut held = Vec::new();
                let mut buf = [0u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    held.extend_from_slice(&buf[..n]);
                    while held.len() >= 4 {
                        let len = usize::from(u16::from_be_bytes([held[2], held[3]]));
                        let (message, whole) = if held[0] & 0xc0 == 0x40 {
                            (4 + len, (4 + len).next_multiple_of(4))
                        } else {
                            (20 + len, 20 + len)
                        };
                        if held.len() < whole {
                            break;
                        }
                        let _ = udp.send(&held[..message]);
                        held.drain(..whole);
                    }
                }
            });
        }
    });
    addr
}

/// The certificate the TLS server shows, for `localhost` alone, and its
/// key.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const CERTIFICATE: &str = "\
-----BEGIN CERTIFICATE-----
MIIBbTCCARKgAwIBAgIJAOObYBlNgWdQMAoGCCqGSM49BAMCMBQxEjAQBgNVBAMM
CWxvY2FsaG9zdDAgFw0yNjEyMDcyMDIwNDFaGA8yMTI2MTExMzIwMjA0MVowFDES
MBAGA1UEAwwJbG9jYWxob3N0MFkwEwYHKoZIzj0CAQYIKoZIzj0DAQcDQgAE9KBm
ApJQMD/1asE6EH/LuLJkAhiQbuQ8x++6D9UnK4jfClWhL+R21JUDRFIPSkMJnB7L
HqENumTEdDjhzt4fE6NLMEkwDAYDVR0TAQH/BAIwADAOBgNVHQ8BAf8EBAMCB4Aw
EwYDVR0lBAwwCgYIKwYBBQUHAwEwFAYDVR0RBA0wC4IJbG9jYWxob3N0MAoGCCqG
SM49BAMCA0kAMEYCIQDG5cHjQgXXW6h6tBjF84aiBmwWRneQ8ETBlFye/uS8ngIh
ANq6pNmvPMemyHkG7M1DBwYy8wzHTM5I9veUazPqwerM
-----END CERTIFICATE-----";
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
const KEY: &str = "\
-----BEGIN PRIVATE KEY-----
MIGHAgEAMBMGByqGSM49AgEGCCqGSM49AwEHBG0wawIBAQQgF75CqPpjSO7hKTsL
XbN1/K6gRw/pXJeKSks0u2g9YluhRANCAAT0oGYCklAwP/VqwToQf8u4smQCGJBu
5DzH77oP1ScriN8KVaEv5HbUlQNEUg9KQwmcHsseoQ26ZMR0OOHO3h8T
-----END PRIVATE KEY-----";

/// A TURN server over TLS: what each connection carries opened and
/// passed on to the TCP server at `server`, its answers sealed back.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn over_tls(server: SocketAddr) -> SocketAddr {
    use std::net::TcpStream;
    use std::sync::Mutex;

    use rustls::ServerConnection;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};

    /// Sends the client what TLS has to; answers whether it could.
    fn send(tls: &mut ServerConnection, mut to: &TcpStream) -> bool {
        while tls.wants_write() {
            if tls.write_tls(&mut to).is_err() {
                return false;
            }
        }
        true
    }

    let certificate = CertificateDer::from_pem_slice(CERTIFICATE.as_bytes()).unwrap();
    let key = PrivateKeyDer::from_pem_slice(KEY.as_bytes()).unwrap();
    let config = Arc::new(
        rustls::ServerConfig::builder_with_provider(Arc::new(rustls_graviola::default_provider()))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .unwrap(),
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for client in listener.incoming().flatten() {
            let tls = Arc::new(Mutex::new(ServerConnection::new(config.clone()).unwrap()));
            let upstream = TcpStream::connect(server).unwrap();
            let (tls_in, mut client_in, client_out, mut upstream_out) = (
                tls.clone(),
                client.try_clone().unwrap(),
                client.try_clone().unwrap(),
                upstream.try_clone().unwrap(),
            );
            std::thread::spawn(move || {
                let mut buf = [0u8; 4096];
                let mut plain = Vec::new();
                while let Ok(n) = client_in.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    plain.clear();
                    {
                        let mut tls = tls_in.lock().unwrap();
                        let mut sealed = &buf[..n];
                        while !sealed.is_empty() {
                            tls.read_tls(&mut sealed).unwrap();
                            if tls.process_new_packets().is_err() {
                                // Its alert told, the connection is done.
                                send(&mut tls, &client_out);
                                return;
                            }
                            let _ = tls.reader().read_to_end(&mut plain);
                        }
                        if !send(&mut tls, &client_out) {
                            break;
                        }
                    }
                    if upstream_out.write_all(&plain).is_err() {
                        break;
                    }
                }
            });
            std::thread::spawn(move || {
                let mut upstream = upstream;
                let mut buf = [0u8; 4096];
                while let Ok(n) = upstream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    let mut tls = tls.lock().unwrap();
                    tls.writer().write_all(&buf[..n]).unwrap();
                    if !send(&mut tls, &client) {
                        break;
                    }
                }
            });
        }
    });
    addr
}

/// The lifetime the relays are told their allocations have.
const SHORT_LIFE: u32 = 2;

/// The server, its allocations said to last [`SHORT_LIFE`] seconds as it
/// makes them: its answers given that lifetime and signed again. Counts the
/// Refresh requests the clients send. A refresh gives the server's own
/// lifetime: clients take none shorter than the default ten minutes.
fn short_lived(server: SocketAddr) -> (SocketAddr, Arc<AtomicUsize>) {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").unwrap());
    let addr = front.local_addr().unwrap();
    let refreshes = Arc::new(AtomicUsize::new(0));
    let counted = refreshes.clone();
    std::thread::spawn(move || {
        let mut backs: HashMap<SocketAddr, UdpSocket> = HashMap::new();
        let mut buf = [0u8; 2048];
        while let Ok((n, from)) = front.recv_from(&mut buf) {
            let back = backs.entry(from).or_insert_with(|| {
                let back = UdpSocket::bind("127.0.0.1:0").unwrap();
                back.connect(server).unwrap();
                let (answers, front) = (back.try_clone().unwrap(), front.clone());
                std::thread::spawn(move || {
                    let mut buf = [0u8; 2048];
                    while let Ok(n) = answers.recv(&mut buf) {
                        let mut message = buf[..n].to_vec();
                        shorten(&mut message);
                        let _ = front.send_to(&message, from);
                    }
                });
                back
            });
            if n >= 20 && buf[..2] == [0x00, 0x04] {
                counted.fetch_add(1, Ordering::Relaxed);
            }
            let _ = back.send(&buf[..n]);
        }
    });
    (addr, refreshes)
}

/// Gives an Allocate success its short lifetime, and signs it again with
/// SHA-256 as the server did.
fn shorten(message: &mut [u8]) {
    if message.get(..2) != Some(&[0x01, 0x03]) {
        return;
    }
    let mut at = 20;
    let mut signed = None;
    while at + 4 <= message.len() {
        let kind = u16::from_be_bytes([message[at], message[at + 1]]);
        let len = usize::from(u16::from_be_bytes([message[at + 2], message[at + 3]]));
        match kind {
            0x000d if len == 4 => {
                let lifetime = u32::from_be_bytes(message[at + 4..at + 8].try_into().unwrap());
                if lifetime != 0 {
                    message[at + 4..at + 8].copy_from_slice(&SHORT_LIFE.to_be_bytes());
                }
            }
            0x001c => signed = Some(at),
            0x8028 => panic!("the server's answers carry a fingerprint"),
            _ => {}
        }
        at += 4 + len.next_multiple_of(4);
    }
    let at = signed.expect("the server signs its answers with SHA-256");
    let key = Sha256::digest(format!("{USER}:{REALM}:{PASSWORD}"));
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&key).unwrap();
    mac.update(&message[..at]);
    message[at + 4..at + 36].copy_from_slice(&mac.finalize().into_bytes());
}

fn relayed(turn: &Turn) -> Config {
    Config::new()
        .ice_server(turn.ice_server())
        .policy(IcePolicy::Relay)
}

#[test]
fn each_server_gives_its_candidates() {
    on_loopback();
    let turn = Turn::start();
    let answering = stun_server();
    // Bound, so that what is sent to it is not refused: it just never
    // answers.
    let silent = UdpSocket::bind("127.0.0.1:0").unwrap();
    let config = Config::new()
        // A name, for the resolver to find.
        .ice_server(IceServer::new(format!(
            "stun:localhost:{}",
            answering.port()
        )))
        .ice_server(IceServer::new(format!(
            "stun:{}",
            silent.local_addr().unwrap()
        )))
        .ice_server(turn.ice_server());
    let started = Instant::now();
    let peer = Peer::new(config).unwrap();
    let _chat = peer
        .open_channel("chat", viso_rtc::Delivery::Ordered)
        .unwrap();
    wait(peer.create_offer()).unwrap();
    let mut found = Vec::new();
    loop {
        match wait(peer.next_event()) {
            Some(Event::Candidate(candidate)) => found.push(candidate),
            Some(Event::CandidatesDone) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    let took = started.elapsed();
    // The kind of each, with the address it gives.
    let kinds: Vec<(String, String)> = found
        .iter()
        .map(|c| {
            let fields: Vec<&str> = c.split_whitespace().collect();
            (fields[7].to_owned(), format!("{}:{}", fields[4], fields[5]))
        })
        .collect();
    let has = |kind: &str, at: &dyn Fn(&str) -> bool| kinds.iter().any(|(k, a)| k == kind && at(a));
    let local = |at: &str| at.starts_with("127.0.0.1:");
    assert!(has("host", &local), "{found:#?}");
    assert!(has("srflx", &|at| at == SEEN), "{found:#?}");
    assert!(has("relay", &local), "{found:#?}");
    assert_eq!(kinds.len(), 3, "{found:#?}");
    // The end of them waited for the server that never answered.
    assert!(took >= Duration::from_secs(4), "done after {took:?}");
    assert!(took < Duration::from_secs(15), "done after {took:?}");
}

#[test]
fn a_call_is_relayed_both_ways() {
    on_loopback();
    let turn = Turn::start();
    let (mut call, chat) = Call::with(relayed(&turn), relayed(&turn));
    call.connected();
    call.until(|call| !call.channels[1].is_empty() && call.gathered.iter().all(|g| *g > 0));
    for told in &call.candidates {
        assert!(!told.is_empty());
        assert!(told.iter().all(|c| c.contains(" typ relay")), "{told:#?}");
    }
    let theirs = call.channels[1].remove(0);
    wait(chat.send("through the relay")).unwrap();
    assert_eq!(
        wait(theirs.receive()),
        Some(Message::Text("through the relay".into()))
    );
    // A run of pieces, in order, the other way.
    let pieces = 64;
    let sender = {
        let theirs = theirs.clone();
        std::thread::spawn(move || {
            for n in 0..pieces {
                wait(theirs.send(vec![n as u8; 16 << 10])).unwrap();
            }
        })
    };
    for n in 0..pieces {
        let Some(Message::Binary(piece)) = wait(chat.receive()) else {
            panic!("piece {n} did not come");
        };
        assert!(piece.len() == 16 << 10 && piece.iter().all(|b| *b == n as u8));
    }
    sender.join().unwrap();
    for peer in &call.peers {
        let path = path_of(peer);
        assert_eq!(path.local_kind, CandidateKind::Relay);
        assert_eq!(path.remote_kind, CandidateKind::Relay);
        assert!(path.is_relayed() && !path.tcp);
    }
    call.peers[0].close();
    call.until(|call| call.states[1].last() == Some(&State::Closed));
}

/// The path `peer` reports, once it reported one.
fn path_of(peer: &Peer) -> Path {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(path) = peer.stats().path {
            return path;
        }
        assert!(std::time::Instant::now() < deadline, "no path reported");
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[test]
fn a_call_is_relayed_over_tcp() {
    on_loopback();
    let turn = Turn::start();
    let tcp = over_tcp(turn.addr);
    let a = Config::new()
        .ice_server(IceServer::new(format!("turn:{tcp}?transport=tcp")).credentials(USER, PASSWORD))
        .policy(IcePolicy::Relay);
    let (mut call, chat) = Call::with(a, relayed(&turn));
    call.connected();
    call.until(|call| !call.channels[1].is_empty());
    assert!(call.candidates[0].iter().all(|c| c.contains(" typ relay")));
    let theirs = call.channels[1].remove(0);
    for n in 0..32 {
        wait(chat.send(vec![n as u8; 4000])).unwrap();
    }
    for n in 0..32 {
        assert_eq!(
            wait(theirs.receive()),
            Some(Message::Binary(vec![n as u8; 4000]))
        );
    }
    wait(theirs.send("back over TCP")).unwrap();
    assert_eq!(
        wait(chat.receive()),
        Some(Message::Text("back over TCP".into()))
    );
    let path = path_of(&call.peers[0]);
    assert!(
        path.local_kind == CandidateKind::Relay && path.tcp,
        "{path:?}"
    );
    assert!(!path_of(&call.peers[1]).tcp);
}

/// Has TURN over TLS trust [`CERTIFICATE`].
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn trust_the_server() {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;

    let certificate = CertificateDer::from_pem_slice(CERTIFICATE.as_bytes()).unwrap();
    viso_rtc::testing::trust(certificate.to_vec());
}

#[test]
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn a_call_is_relayed_over_tls() {
    on_loopback();
    trust_the_server();
    let turn = Turn::start();
    let tls = over_tls(over_tcp(turn.addr));
    let a = Config::new()
        .ice_server(
            IceServer::new(format!("turns:localhost:{}", tls.port())).credentials(USER, PASSWORD),
        )
        .policy(IcePolicy::Relay);
    let (mut call, chat) = Call::with(a, relayed(&turn));
    call.connected();
    call.until(|call| !call.channels[1].is_empty());
    assert!(call.candidates[0].iter().all(|c| c.contains(" typ relay")));
    let theirs = call.channels[1].remove(0);
    for n in 0..32 {
        wait(chat.send(vec![n as u8; 4000])).unwrap();
    }
    for n in 0..32 {
        assert_eq!(
            wait(theirs.receive()),
            Some(Message::Binary(vec![n as u8; 4000]))
        );
    }
    wait(theirs.send("back over TLS")).unwrap();
    assert_eq!(
        wait(chat.receive()),
        Some(Message::Text("back over TLS".into()))
    );
    let path = path_of(&call.peers[0]);
    assert!(
        path.local_kind == CandidateKind::Relay && path.tcp,
        "{path:?}"
    );
}

#[test]
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
fn a_server_its_certificate_does_not_name_relays_nothing() {
    on_loopback();
    trust_the_server();
    let turn = Turn::start();
    let tls = over_tls(over_tcp(turn.addr));
    // The certificate names `localhost`, not the address.
    let config = Config::new()
        .ice_server(IceServer::new(format!("turns:{tls}")).credentials(USER, PASSWORD));
    let started = Instant::now();
    let peer = Peer::new(config).unwrap();
    let _chat = peer
        .open_channel("chat", viso_rtc::Delivery::Ordered)
        .unwrap();
    wait(peer.create_offer()).unwrap();
    let mut found = Vec::new();
    loop {
        match wait(peer.next_event()) {
            Some(Event::Candidate(candidate)) => found.push(candidate),
            Some(Event::CandidatesDone) => break,
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(!found.is_empty(), "no host candidates");
    assert!(
        found.iter().all(|c| !c.contains(" typ relay")),
        "{found:#?}"
    );
    let took = started.elapsed();
    assert!(took < Duration::from_secs(4), "done after {took:?}");
}

#[test]
fn allocations_are_refreshed_before_they_end() {
    on_loopback();
    let turn = Turn::start();
    let (short, refreshes) = short_lived(turn.addr);
    let config = || {
        Config::new()
            .ice_server(IceServer::new(format!("turn:{short}")).credentials(USER, PASSWORD))
            .policy(IcePolicy::Relay)
    };
    let (mut call, chat) = Call::with(config(), config());
    call.connected();
    call.until(|call| !call.channels[1].is_empty());
    let theirs = call.channels[1].remove(0);
    // Past twice the lifetime, the call still carries.
    let until = Instant::now() + Duration::from_secs(u64::from(SHORT_LIFE) * 2 + 1);
    let mut n = 0u32;
    while Instant::now() < until {
        wait(chat.send(n.to_string())).unwrap();
        assert_eq!(wait(theirs.receive()), Some(Message::Text(n.to_string())));
        n += 1;
        std::thread::sleep(Duration::from_millis(200));
    }
    // Each of the two relays refreshed before its allocation ended.
    let refreshed = refreshes.load(Ordering::Relaxed);
    assert!(refreshed >= 2, "{refreshed} refreshes");
    assert!(
        call.states
            .iter()
            .all(|s| s.last() == Some(&State::Connected))
    );
}

#[test]
fn a_call_whose_relay_is_gone_fails() {
    on_loopback();
    let mut turn = Turn::start();
    let patient = |config: Config| config.timeout(Duration::from_secs(2));
    let (mut call, _chat) = Call::with(patient(relayed(&turn)), patient(relayed(&turn)));
    call.connected();
    let stopped = Instant::now();
    turn.stop();
    call.until(|call| {
        call.states
            .iter()
            .all(|states| states.last() == Some(&State::Failed))
    });
    // Taken as lost some seconds after the last was heard, failed once the
    // call's patience ran out.
    let took = stopped.elapsed();
    assert!(took < Duration::from_secs(12), "failed after {took:?}");
    for states in &call.states {
        let at = states.len() - 2;
        assert_eq!(&states[at..], &[State::Disconnected, State::Failed]);
    }
    // The side that offered asked to look for another path.
    assert!(call.negotiate[0] > 0);
    // Each told its call bad as the path went.
    for told in &call.quality {
        assert_eq!(told.last(), Some(&Quality::Bad), "{told:?}");
    }
}
