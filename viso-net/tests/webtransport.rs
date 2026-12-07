//! WebTransport against a server of another implementation's, on this
//! machine, its certificate trusted by its hash. The client runs on the
//! crate's own `block_on`, no async runtime of its own.

#![cfg(all(feature = "webtransport", not(target_arch = "wasm32")))]

use std::sync::OnceLock;
use std::sync::mpsc;
use std::time::Duration;

use viso_net::{Client, Error, block_on};
use wtransport::{Endpoint, Identity, ServerConfig, VarInt};

struct Server {
    port: u16,
    hash: [u8; 32],
    /// What the server saw of each session: its path and headers, then
    /// the code and reason a client closed it with.
    seen: std::sync::Mutex<mpsc::Receiver<String>>,
    /// What came for sessions other than the one a test looked for.
    kept: std::sync::Mutex<Vec<String>>,
}

fn server() -> &'static Server {
    static SERVER: OnceLock<Server> = OnceLock::new();
    SERVER.get_or_init(|| {
        let (ready_tx, ready) = mpsc::channel();
        let (seen_tx, seen) = mpsc::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let identity = Identity::self_signed(["localhost", "127.0.0.1", "::1"]).unwrap();
                let hash = *identity.certificate_chain().as_slice()[0].hash().as_ref();
                let config = ServerConfig::builder()
                    .with_bind_default(0)
                    .with_identity(identity)
                    .build();
                let endpoint = Endpoint::server(config).unwrap();
                ready_tx
                    .send((endpoint.local_addr().unwrap().port(), hash))
                    .unwrap();
                loop {
                    let incoming = endpoint.accept().await;
                    let seen = seen_tx.clone();
                    tokio::spawn(async move {
                        let Ok(request) = incoming.await else { return };
                        serve(request, seen).await;
                    });
                }
            });
        });
        let (port, hash) = ready.recv().unwrap();
        Server {
            port,
            hash,
            seen: std::sync::Mutex::new(seen),
            kept: std::sync::Mutex::default(),
        }
    })
}

async fn serve(request: wtransport::endpoint::SessionRequest, seen: mpsc::Sender<String>) {
    let path = request.path().to_owned();
    let mut headers: Vec<String> = request
        .headers()
        .iter()
        .filter(|(name, _)| name.starts_with("x-") || *name == "authorization")
        .map(|(name, value)| format!("{name}={value}"))
        .collect();
    headers.sort();
    let route = path.split('?').next().unwrap_or_default().to_owned();
    if route == "/missing" {
        request.not_found().await;
        return;
    }
    let Ok(connection) = request.accept().await else {
        return;
    };
    let _ = seen.send(format!("{path} {}", headers.join(" ")));
    match route.as_str() {
        "/close" => {
            tokio::time::sleep(Duration::from_millis(50)).await;
            connection.close(VarInt::from_u32(7), b"bye");
        }
        "/reset" => {
            if let Ok((mut send, _recv)) = connection.accept_bi().await {
                let _ = send.write_all(b"partial").await;
                let _ = send.reset(VarInt::from_u32(9));
            }
            connection.closed().await;
        }
        "/watch" => {
            // The server's library tells the client's close through what
            // waits on the session.
            let closed = connection
                .accept_bi()
                .await
                .err()
                .map(|error| error.to_string());
            let _ = seen.send(format!("{route} closed {}", closed.unwrap_or_default()));
        }
        _ => echo(connection).await,
    }
}

/// Echoes each stream and datagram; a datagram `push` has the server open
/// a stream of its own both ways and one to the client.
async fn echo(connection: wtransport::Connection) {
    let connection = std::sync::Arc::new(connection);
    let bi = {
        let connection = connection.clone();
        tokio::spawn(async move {
            while let Ok((mut send, mut recv)) = connection.accept_bi().await {
                tokio::spawn(async move {
                    let mut all = Vec::new();
                    let mut buf = [0u8; 4096];
                    while let Ok(Some(n)) = recv.read(&mut buf).await {
                        all.extend_from_slice(&buf[..n]);
                    }
                    let _ = send.write_all(&all).await;
                    let _ = send.finish().await;
                });
            }
        })
    };
    let uni = {
        let connection = connection.clone();
        tokio::spawn(async move {
            while let Ok(mut recv) = connection.accept_uni().await {
                let connection = connection.clone();
                tokio::spawn(async move {
                    let mut all = b"uni:".to_vec();
                    let mut buf = [0u8; 4096];
                    while let Ok(Some(n)) = recv.read(&mut buf).await {
                        all.extend_from_slice(&buf[..n]);
                    }
                    let mut send = connection.open_uni().await.unwrap().await.unwrap();
                    let _ = send.write_all(&all).await;
                    let _ = send.finish().await;
                });
            }
        })
    };
    while let Ok(datagram) = connection.receive_datagram().await {
        let payload = datagram.payload();
        if &payload[..] == b"push" {
            let (mut send, mut recv) = connection.open_bi().await.unwrap().await.unwrap();
            send.write_all(b"pushed").await.unwrap();
            send.finish().await.unwrap();
            let mut reply = vec![0u8; 64];
            let n = recv.read(&mut reply).await.unwrap().unwrap_or(0);
            let _ = connection.send_datagram(&reply[..n]);
        } else {
            let _ = connection.send_datagram(payload);
        }
    }
    bi.abort();
    uni.abort();
}

fn client() -> Client {
    Client::builder()
        .base_url(format!("https://localhost:{}", server().port))
        .header("x-client", "1")
        .on_request(|request| {
            request.headers.set("x-intercepted", "yes");
            Ok(())
        })
        .build()
}

/// What the server saw next of the session at `route`.
fn seen(route: &str) -> String {
    let server = server();
    let mut kept = server.kept.lock().unwrap();
    if let Some(at) = kept.iter().position(|seen| seen.starts_with(route)) {
        return kept.remove(at);
    }
    let seen = server.seen.lock().unwrap();
    loop {
        let next = seen
            .recv_timeout(Duration::from_secs(5))
            .expect("the server saw the session");
        if next.starts_with(route) {
            return next;
        }
        kept.push(next);
    }
}

#[test]
fn streams_and_datagrams_echo_through_a_session() {
    let server = server();
    block_on(async {
        let session = client()
            .webtransport("/echo")
            .query("room", 7)
            .bearer("token")
            .certificate_hash(server.hash)
            .timeout(Duration::from_secs(5))
            .connect()
            .await
            .unwrap();
        assert_eq!(
            seen("/echo?room=7"),
            "/echo?room=7 authorization=Bearer token x-client=1 x-intercepted=yes"
        );

        let (mut send, recv) = session.open_bi().await.unwrap();
        let big = vec![7u8; 300_000];
        send.write(b"hello ").await.unwrap();
        send.write(&big).await.unwrap();
        send.finish().unwrap();
        let back = recv.read_to_end(1 << 20).await.unwrap();
        assert_eq!(&back[..6], b"hello ");
        assert_eq!(back.len(), 6 + big.len());

        let mut send = session.open_uni().await.unwrap();
        send.write(b"one way").await.unwrap();
        send.finish().unwrap();
        let mut recv = session.accept_uni().await.unwrap().unwrap();
        let mut back = Vec::new();
        let mut buf = [0u8; 3];
        while let Some(n) = recv.read(&mut buf).await.unwrap() {
            back.extend_from_slice(&buf[..n]);
        }
        assert_eq!(back, b"uni:one way");

        assert!(session.max_datagram_size().unwrap() > 1000);
        // Datagrams may be lost, even here: send until one comes back.
        let mut echoed = None;
        for _ in 0..20 {
            session.send_datagram(b"ping").unwrap();
            let wait = viso_net::sleep(Duration::from_millis(200));
            if let Some(got) = race(session.receive_datagram(), wait).await {
                echoed = Some(got.unwrap().unwrap());
                break;
            }
        }
        assert_eq!(echoed.as_deref(), Some(&b"ping"[..]));
        let too_big = vec![0u8; 64 << 10];
        assert!(matches!(
            session.send_datagram(&too_big),
            Err(Error::Body(_))
        ));

        // The server opens a stream both ways.
        let (mut send, mut recv) = loop {
            session.send_datagram(b"push").unwrap();
            let wait = viso_net::sleep(Duration::from_millis(200));
            if let Some(accepted) = race(session.accept_bi(), wait).await {
                break accepted.unwrap().unwrap();
            }
        };
        assert_eq!(recv.read_chunk().await.unwrap().unwrap(), b"pushed");
        assert_eq!(recv.read_chunk().await.unwrap(), None);
        send.write(b"thanks").await.unwrap();
        send.finish().unwrap();

        session.close(0, "").await.unwrap();
        assert_eq!(session.closed(), Some((0, String::new())));
        assert!(matches!(
            session.open_bi().await,
            Err(Error::SessionClosed(0, _))
        ));
        assert!(session.accept_bi().await.unwrap().is_none());
    });
}

#[test]
fn a_refused_session_fails_with_its_status() {
    let server = server();
    block_on(async {
        let refused = client()
            .webtransport("/missing")
            .certificate_hash(server.hash)
            .connect()
            .await
            .unwrap_err();
        assert_eq!(refused.status(), Some(404), "{refused}");
    });
}

#[test]
fn a_certificate_not_trusted_fails_the_handshake() {
    let server = server();
    block_on(async {
        let mut other = server.hash;
        other[0] ^= 1;
        let refused = client()
            .webtransport("/echo")
            .certificate_hash(other)
            .connect()
            .await
            .unwrap_err();
        assert!(matches!(refused, Error::Tls(_)), "{refused}");
        // Nor does the system trust a certificate of the server's making.
        let refused = client().webtransport("/echo").connect().await.unwrap_err();
        assert!(matches!(refused, Error::Tls(_)), "{refused}");
    });
}

#[test]
fn the_servers_close_ends_the_session() {
    let server = server();
    block_on(async {
        let session = client()
            .webtransport("/close")
            .certificate_hash(server.hash)
            .connect()
            .await
            .unwrap();
        assert!(session.accept_bi().await.unwrap().is_none());
        assert!(session.receive_datagram().await.unwrap().is_none());
        assert_eq!(session.closed(), Some((7, "bye".into())));
        assert!(matches!(
            session.send_datagram(b"x"),
            Err(Error::SessionClosed(7, _))
        ));
    });
}

#[test]
fn the_clients_close_reaches_the_server() {
    let server = server();
    block_on(async {
        let session = client()
            .webtransport("/watch")
            .certificate_hash(server.hash)
            .connect()
            .await
            .unwrap();
        seen("/watch ");
        session.close(42, "done").await.unwrap();
        let closed = seen("/watch closed");
        assert!(closed.contains("42") && closed.contains("done"), "{closed}");
    });
}

#[test]
fn a_reset_stream_fails_with_its_code() {
    let server = server();
    block_on(async {
        let session = client()
            .webtransport("/reset")
            .certificate_hash(server.hash)
            .connect()
            .await
            .unwrap();
        let (mut send, mut recv) = session.open_bi().await.unwrap();
        send.write(b"go").await.unwrap();
        let failed = loop {
            match recv.read_chunk().await {
                Ok(Some(_)) => {}
                other => break other,
            }
        };
        assert!(matches!(failed, Err(Error::Reset(9))), "{failed:?}");
    });
}

#[test]
fn dropping_the_future_gives_the_session_up() {
    let server = server();
    block_on(async {
        let opening = client()
            .webtransport("/echo")
            .certificate_hash(server.hash)
            .connect();
        drop(opening);
        let token = viso_net::CancelToken::new();
        token.cancel();
        let cancelled = client()
            .webtransport("/echo")
            .certificate_hash(server.hash)
            .cancel_with(&token)
            .connect()
            .await
            .unwrap_err();
        assert!(matches!(cancelled, Error::Cancelled));
    });
}

/// The first of `a` and `b` to finish: `Some` of `a`'s answer, or `None`
/// where `b` finished first.
async fn race<A: std::future::Future, B: std::future::Future>(a: A, b: B) -> Option<A::Output> {
    let (mut a, mut b) = (std::pin::pin!(a), std::pin::pin!(b));
    std::future::poll_fn(|cx| {
        if let std::task::Poll::Ready(done) = a.as_mut().poll(cx) {
            return std::task::Poll::Ready(Some(done));
        }
        b.as_mut().poll(cx).map(|_| None)
    })
    .await
}
