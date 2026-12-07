//! A LiveKit server for the tests, on free ports of the loopback, and
//! tokens for it.

#![allow(dead_code)]

pub mod chrome;

use std::net::{Shutdown, TcpListener, TcpStream, UdpSocket};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use viso_livekit::{AccessToken, VideoGrants};

pub const KEY: &str = "devkey";
pub const SECRET: &str = "devsecret-devsecret-devsecret-0123";

/// A server running until dropped.
pub struct Server {
    child: Child,
    pub url: String,
    port: u16,
}

impl Server {
    /// The server, where its binary is installed: `VISO_LIVEKIT_SERVER`
    /// names it, else `livekit-server` on the path.
    pub fn start() -> Option<Server> {
        let binary =
            std::env::var("VISO_LIVEKIT_SERVER").unwrap_or_else(|_| "livekit-server".into());
        let (port, tcp) = (free_tcp(), free_tcp());
        let udp = free_udp();
        let config = format!(
            "port: {port}\n\
             bind_addresses: [\"127.0.0.1\"]\n\
             rtc:\n  tcp_port: {tcp}\n  udp_port: {udp}\n  use_external_ip: false\n  \
             enable_loopback_candidate: true\n\
             keys:\n  {KEY}: {SECRET}\n\
             logging:\n  level: warn\n"
        );
        let child = match Command::new(&binary)
            .args(["--config-body", &config, "--node-ip", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                eprintln!("no LiveKit server ({binary}: {error}): skipped");
                return None;
            }
        };
        let server = Server {
            child,
            url: format!("ws://127.0.0.1:{port}"),
            port,
        };
        let deadline = Instant::now() + Duration::from_secs(15);
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(
                Instant::now() < deadline,
                "the LiveKit server did not start"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        Some(server)
    }

    /// A token for `identity` to join `room` and do everything there.
    pub fn token(&self, room: &str, identity: &str) -> String {
        AccessToken::new(KEY, SECRET)
            .identity(identity)
            .name(identity)
            .grants(VideoGrants {
                room: room.into(),
                room_join: true,
                can_publish: true,
                can_subscribe: true,
                can_publish_data: true,
                can_update_own_metadata: true,
                ..VideoGrants::default()
            })
            .to_jwt()
    }
}

/// A way to the server's signal port whose connections are cut at will,
/// as a network lost cuts them.
pub struct Proxy {
    pub url: String,
    open: Arc<Mutex<Vec<TcpStream>>>,
}

impl Proxy {
    pub fn start(server: &Server) -> Proxy {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let upstream = server.port;
        let open = Arc::new(Mutex::new(Vec::new()));
        let kept = open.clone();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let Ok(client) = client else {
                    break;
                };
                let Ok(server) = TcpStream::connect(("127.0.0.1", upstream)) else {
                    continue;
                };
                let mut kept = kept.lock().unwrap();
                kept.push(client.try_clone().unwrap());
                kept.push(server.try_clone().unwrap());
                pipe(client.try_clone().unwrap(), server.try_clone().unwrap());
                pipe(server, client);
            }
        });
        Proxy {
            url: format!("ws://127.0.0.1:{port}"),
            open,
        }
    }

    /// Cuts every connection made through it.
    pub fn cut(&self) {
        for stream in self.open.lock().unwrap().drain(..) {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }
}

fn pipe(mut from: TcpStream, mut to: TcpStream) {
    std::thread::spawn(move || {
        let _ = std::io::copy(&mut from, &mut to);
        let _ = to.shutdown(Shutdown::Write);
    });
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn free_tcp() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn free_udp() -> u16 {
    UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// Runs `future` to its end, failing past `seconds`.
pub fn within<T>(seconds: u64, future: impl Future<Output = T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    viso_net::block_on(async {
        let mut future = std::pin::pin!(future);
        let mut timer = std::pin::pin!(viso_net::sleep(Duration::from_secs(seconds)));
        std::future::poll_fn(|cx| {
            if let std::task::Poll::Ready(out) = future.as_mut().poll(cx) {
                return std::task::Poll::Ready(out);
            }
            if timer.as_mut().poll(cx).is_ready() || Instant::now() > deadline {
                panic!("not done within {seconds} s");
            }
            std::task::Poll::Pending
        })
        .await
    })
}
