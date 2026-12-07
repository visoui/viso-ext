//! A call with Chrome's own WebRTC: a page on a server of the test's,
//! headless, is the other side, its signaling over the server's HTTP. The
//! page echoes what its data channels carry. Passed over where there is no
//! Chrome: `CHROME` names one where it is not where it is looked for.

#![cfg(not(target_arch = "wasm32"))]

use std::collections::VecDeque;
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::pin::pin;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use viso_rtc::{DataChannel, Delivery, Event, Message, Peer, State};

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><script>
const mode = new URLSearchParams(location.search).get("mode");
const pc = new RTCPeerConnection();
const send = (kind, body) => fetch("/send", { method: "POST", body: kind + "\n" + (body ?? "") });
const echo = (channel) => {
  channel.binaryType = "arraybuffer";
  channel.onopen = () => send("open", channel.label);
  channel.onmessage = (m) => channel.send(m.data);
  channel.onclose = () => send("channel-closed", channel.label);
};
pc.onicecandidate = (e) => { if (e.candidate && e.candidate.candidate) send("candidate", e.candidate.candidate); };
pc.ondatachannel = (e) => { echo(e.channel); send("channel", e.channel.label + " " + e.channel.ordered); };
pc.onconnectionstatechange = () => send("state", pc.connectionState);
window.onerror = (m) => send("error", String(m));
(async () => {
  if (mode === "offer") {
    echo(pc.createDataChannel("page"));
    await pc.setLocalDescription(await pc.createOffer());
    send("offer", pc.localDescription.sdp);
  }
  for (;;) {
    const text = await (await fetch("/poll")).text();
    if (!text) continue;
    const at = text.indexOf("\n");
    const kind = text.slice(0, at), body = text.slice(at + 1);
    try {
      if (kind === "offer") {
        await pc.setRemoteDescription({ type: "offer", sdp: body });
        await pc.setLocalDescription(await pc.createAnswer());
        send("answer", pc.localDescription.sdp);
      } else if (kind === "answer") {
        await pc.setRemoteDescription({ type: "answer", sdp: body });
      } else if (kind === "candidate") {
        await pc.addIceCandidate({ candidate: body, sdpMLineIndex: 0 });
      }
    } catch (e) { send("error", kind + ": " + e); }
  }
})();
</script>"#;

/// What the test hears: the page's messages and the call's events.
enum Heard {
    Page(String, String),
    Call(Event),
}

/// The test's server: the page, and its signaling both ways.
struct Server {
    port: u16,
    to_page: Arc<(Mutex<VecDeque<String>>, Condvar)>,
}

impl Server {
    fn start(heard: mpsc::Sender<Heard>) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let to_page: Arc<(Mutex<VecDeque<String>>, Condvar)> = Arc::default();
        let queue = to_page.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (queue, heard) = (queue.clone(), heard.clone());
                std::thread::spawn(move || serve(stream, &queue, &heard));
            }
        });
        Server { port, to_page }
    }

    fn tell(&self, kind: &str, body: &str) {
        let (queue, ready) = &*self.to_page;
        queue.lock().unwrap().push_back(format!("{kind}\n{body}"));
        ready.notify_all();
    }
}

fn serve(
    stream: TcpStream,
    to_page: &(Mutex<VecDeque<String>>, Condvar),
    heard: &mpsc::Sender<Heard>,
) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_owned();
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; length];
    let _ = reader.read_exact(&mut body);
    let (kind, answer) = if path == "/send" {
        let body = String::from_utf8_lossy(&body).into_owned();
        let (kind, rest) = body.split_once('\n').unwrap_or((&body, ""));
        let _ = heard.send(Heard::Page(kind.to_owned(), rest.to_owned()));
        ("text/plain", String::new())
    } else if path == "/poll" {
        let (queue, ready) = to_page;
        let queue = queue.lock().unwrap();
        let (mut queue, _) = ready
            .wait_timeout_while(queue, Duration::from_secs(10), |q| q.is_empty())
            .unwrap();
        ("text/plain", queue.pop_front().unwrap_or_default())
    } else {
        ("text/html", PAGE.to_owned())
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n{answer}",
        answer.len()
    );
}

/// Chrome, headless, on a profile of its own that goes with it.
struct Chrome {
    child: Child,
    profile: PathBuf,
}

impl Chrome {
    fn find() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("CHROME") {
            return Some(path.into());
        }
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.exists())
    }

    fn open(binary: &PathBuf, url: &str) -> Chrome {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let profile =
            std::env::temp_dir().join(format!("viso-rtc-chrome-{}-{run}", std::process::id()));
        let child = Command::new(binary)
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--disable-extensions",
                // The page's candidates as addresses, not `.local` names.
                "--disable-features=WebRtcHideLocalIpsWithMdns",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Chrome starts");
        Chrome { child, profile }
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}

fn block_on<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let deadline = Instant::now() + Duration::from_secs(20);
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        let now = Instant::now();
        assert!(now < deadline, "timed out");
        std::thread::park_timeout(deadline - now);
    }
}

/// A call with a page, the page offering where `page_offers`.
struct Session {
    peer: Peer,
    server: Server,
    heard: mpsc::Receiver<Heard>,
    _chrome: Chrome,
}

impl Session {
    fn open(page_offers: bool) -> Option<Session> {
        let Some(binary) = Chrome::find() else {
            eprintln!("no Chrome here: passed over");
            return None;
        };
        let (tell, heard) = mpsc::channel();
        let server = Server::start(tell.clone());
        let peer = Peer::new(Default::default()).unwrap();
        let events = peer.clone();
        std::thread::spawn(move || {
            while let Some(event) = block_on_forever(events.next_event()) {
                if tell.send(Heard::Call(event)).is_err() {
                    break;
                }
            }
        });
        let mode = if page_offers { "offer" } else { "answer" };
        let chrome = Chrome::open(
            &binary,
            &format!("http://127.0.0.1:{}/?mode={mode}", server.port),
        );
        Some(Session {
            peer,
            server,
            heard,
            _chrome: chrome,
        })
    }

    /// Takes what is heard, passing descriptions and candidates on, until
    /// `done` says the test has what it waits for.
    fn until(&self, what: &str, mut done: impl FnMut(&Heard) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let heard = self
                .heard
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("timed out waiting for {what}"));
            match &heard {
                Heard::Page(kind, body) => match kind.as_str() {
                    "offer" => {
                        let answer = self.peer.accept_offer(body).unwrap();
                        self.server.tell("answer", &answer);
                    }
                    "answer" => self.peer.accept_answer(body).unwrap(),
                    "candidate" => self.peer.add_candidate(body).unwrap(),
                    "error" => panic!("the page failed: {body}"),
                    _ => {}
                },
                Heard::Call(Event::Candidate(candidate)) => {
                    self.server.tell("candidate", candidate);
                }
                Heard::Call(_) => {}
            }
            if done(&heard) {
                return;
            }
        }
    }
}

/// Runs `future` to its end with no deadline: the thread taking a call's
/// events waits as long as the call lasts.
fn block_on_forever<F: Future>(future: F) -> F::Output {
    struct Unpark(std::thread::Thread);
    impl Wake for Unpark {
        fn wake(self: Arc<Self>) {
            self.0.unpark();
        }
    }
    let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(out) = future.as_mut().poll(&mut cx) {
            return out;
        }
        std::thread::park();
    }
}

/// Sends text, bytes and a run of pieces through `channel`, each echoed
/// back by the page as sent.
fn echoes(channel: &DataChannel) {
    block_on(channel.send("hello")).unwrap();
    assert_eq!(
        block_on(channel.receive()),
        Some(Message::Text("hello".into()))
    );
    let bytes: Vec<u8> = (0..1000).map(|i| i as u8).collect();
    block_on(channel.send(bytes.clone())).unwrap();
    assert_eq!(block_on(channel.receive()), Some(Message::Binary(bytes)));
    let pieces = 64;
    let sender = {
        let channel = channel.clone();
        std::thread::spawn(move || {
            for n in 0..pieces {
                block_on(channel.send(vec![n as u8; 16 << 10])).unwrap();
            }
        })
    };
    for n in 0..pieces {
        let Some(Message::Binary(piece)) = block_on(channel.receive()) else {
            panic!("piece {n} did not come back");
        };
        assert_eq!(piece.len(), 16 << 10);
        assert!(
            piece.iter().all(|b| *b == n as u8),
            "piece {n} out of order"
        );
    }
    sender.join().unwrap();
}

#[test]
fn a_page_answers_and_echoes() {
    let Some(session) = Session::open(false) else {
        return;
    };
    let chat = session
        .peer
        .open_channel("chat", Delivery::Ordered)
        .unwrap();
    // The page is told the offer once it asks for what it is told.
    session
        .server
        .tell("offer", &session.peer.create_offer().unwrap());
    session.until(
        "the page's answer",
        |heard| matches!(heard, Heard::Page(kind, _) if kind == "answer"),
    );
    let mut connected = false;
    let mut opened = false;
    session.until("the call and its channel", |heard| {
        match heard {
            Heard::Call(Event::State(State::Connected)) => connected = true,
            Heard::Page(kind, body) if kind == "channel" => {
                assert_eq!(body, "chat true");
                opened = true;
            }
            _ => {}
        }
        connected && opened
    });
    echoes(&chat);
    assert_eq!(session.peer.state(), State::Connected);

    // The call ends on the page too.
    session.peer.close();
    session.until("the page's channel to close", |heard| {
        matches!(heard, Heard::Page(kind, body) if kind == "channel-closed" && body == "chat")
    });
}

#[test]
fn a_page_offers_and_echoes() {
    let Some(session) = Session::open(true) else {
        return;
    };
    let mut channel = None;
    let mut connected = false;
    session.until("the page's channel", |heard| {
        match heard {
            Heard::Call(Event::Channel(opened)) => channel = Some(opened.clone()),
            Heard::Call(Event::State(State::Connected)) => connected = true,
            _ => {}
        }
        connected && channel.is_some()
    });
    let channel = channel.unwrap();
    assert_eq!(channel.label(), "page");
    assert_eq!(channel.delivery(), Delivery::Ordered);
    echoes(&channel);
    // A channel of this side's opens on the call the page offered.
    let more = session
        .peer
        .open_channel("more", Delivery::Unordered)
        .unwrap();
    session.until("the page to see it", |heard| {
        matches!(heard, Heard::Page(kind, body) if kind == "channel" && body == "more false")
    });
    block_on(more.send("again")).unwrap();
    assert_eq!(
        block_on(more.receive()),
        Some(Message::Text("again".into()))
    );
    session.peer.close();
}
