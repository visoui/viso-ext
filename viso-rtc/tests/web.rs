//! Calls in the browser, on the crate's web backend: the `web_page`
//! example, built for `wasm32-unknown-unknown` and its glue made by the
//! `wasm-bindgen` CLI, opened in headless Chrome. Two pages call each
//! other through the test's server, and a native peer calls a page. Passed
//! over where there is no Chrome, no `wasm-bindgen` or no wasm target.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
use std::task::{Context, Poll, Wake, Waker};
use std::time::{Duration, Instant};

use common::chrome::Chrome;
use viso_rtc::{
    AudioSource, Delivery, Event, Matrix, Message, Peer, Pixels, RemoteAudio, RemoteVideo, State,
    VideoFrame, VideoInput,
};

/// The page, built once: the directory it is served from.
fn page() -> Option<&'static Path> {
    static PAGE: OnceLock<Option<PathBuf>> = OnceLock::new();
    PAGE.get_or_init(build).as_deref()
}

fn build() -> Option<PathBuf> {
    if Command::new("wasm-bindgen")
        .arg("--version")
        .output()
        .is_err()
    {
        eprintln!("no wasm-bindgen here: passed over");
        return None;
    }
    let tmp = Path::new(env!("CARGO_TARGET_TMPDIR"));
    // A target of its own: the one the tests run from stays locked.
    let target = tmp.join("web-build");
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".into());
    let built = Command::new(cargo)
        .args(["build", "--example", "web_page", "--target"])
        .arg("wasm32-unknown-unknown")
        .args([
            "--no-default-features",
            "--features",
            "camera",
            "--manifest-path",
        ])
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml"))
        .arg("--target-dir")
        .arg(&target)
        .env_remove("CARGO_TARGET_DIR")
        .status()
        .expect("cargo runs");
    if !built.success() {
        eprintln!("the page did not build for wasm32-unknown-unknown: passed over");
        return None;
    }
    let out = tmp.join("web-page");
    let _ = std::fs::remove_dir_all(&out);
    let bound = Command::new("wasm-bindgen")
        .args(["--target", "web", "--no-typescript", "--out-dir"])
        .arg(&out)
        .arg(target.join("wasm32-unknown-unknown/debug/examples/web_page.wasm"))
        .status()
        .expect("wasm-bindgen runs");
    assert!(bound.success(), "wasm-bindgen failed");
    std::fs::write(
        out.join("index.html"),
        r#"<!doctype html><meta charset="utf-8"><script type="module">
import init from "./web_page.js";
init();
</script>"#,
    )
    .unwrap();
    Some(out)
}

/// What a side told the test: who, and what.
struct Told {
    from: String,
    kind: String,
    body: String,
}

/// What is waiting for each side, and the bell rung when more comes.
type Queues = Arc<(Mutex<HashMap<String, VecDeque<String>>>, Condvar)>;

/// The test's server: the page's files, and the signaling between the
/// sides, each polling for what is for it. What is for a side not polling
/// comes to the test.
struct Server {
    port: u16,
    queues: Queues,
    told: mpsc::Receiver<Told>,
}

impl Server {
    fn start(dir: &'static Path, pages: &[&str]) -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let queues = Queues::default();
        {
            let mut map = queues.0.lock().unwrap();
            for page in pages {
                map.insert((*page).to_owned(), VecDeque::new());
            }
        }
        let (tell, told) = mpsc::channel();
        let shared = queues.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let (queues, tell) = (shared.clone(), tell.clone());
                std::thread::spawn(move || serve(stream, dir, &queues, &tell));
            }
        });
        Server { port, queues, told }
    }

    fn url(&self, query: &str) -> String {
        format!("http://127.0.0.1:{}/{query}", self.port)
    }

    /// Sends the page `to` a message of `kind`.
    fn tell(&self, to: &str, kind: &str, body: &str) {
        let (queues, ready) = &*self.queues;
        if let Some(queue) = queues.lock().unwrap().get_mut(to) {
            queue.push_back(format!("{kind}\n{body}"));
        }
        ready.notify_all();
    }

    /// The next thing a side told, within what is left of `deadline`;
    /// fails on a page's error, or past the deadline, telling `what` was
    /// waited for.
    fn next(&self, deadline: Instant, what: impl FnOnce() -> String) -> Told {
        let left = deadline.saturating_duration_since(Instant::now());
        let told = self
            .told
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("timed out waiting for {}", what()));
        if told.kind == "report" && told.body.starts_with("error") {
            panic!("page {} failed: {}", told.from, told.body);
        }
        told
    }
}

fn query<'a>(path: &'a str, key: &str) -> &'a str {
    let query = path.split_once('?').map_or("", |(_, q)| q);
    query
        .split('&')
        .find_map(|pair| pair.strip_prefix(key)?.strip_prefix('='))
        .unwrap_or("")
}

fn serve(
    stream: TcpStream,
    dir: &Path,
    queues: &(Mutex<HashMap<String, VecDeque<String>>>, Condvar),
    tell: &mpsc::Sender<Told>,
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
    let (status, kind, answer): (&str, &str, Vec<u8>) = if path.starts_with("/send") {
        let (from, to) = (query(&path, "from"), query(&path, "to"));
        let body = String::from_utf8_lossy(&body).into_owned();
        let (queues_of, ready) = queues;
        let mut queues_of = queues_of.lock().unwrap();
        match queues_of.get_mut(to) {
            Some(queue) => {
                queue.push_back(body);
                ready.notify_all();
            }
            None => {
                let (kind, rest) = body.split_once('\n').unwrap_or((&body, ""));
                let _ = tell.send(Told {
                    from: from.to_owned(),
                    kind: kind.to_owned(),
                    body: rest.to_owned(),
                });
            }
        }
        ("200 OK", "text/plain", Vec::new())
    } else if path.starts_with("/poll") {
        let me = query(&path, "me").to_owned();
        let (queues_of, ready) = queues;
        let queues_of = queues_of.lock().unwrap();
        let (mut queues_of, _) = ready
            .wait_timeout_while(queues_of, Duration::from_secs(10), |q| {
                q.get(&me).is_some_and(|q| q.is_empty())
            })
            .unwrap();
        let next = queues_of
            .get_mut(&me)
            .and_then(|q| q.pop_front())
            .unwrap_or_default();
        ("200 OK", "text/plain", next.into_bytes())
    } else {
        let file = path.split('?').next().unwrap_or("/");
        let file = if file == "/" { "/index.html" } else { file };
        let at = dir.join(file.trim_start_matches('/'));
        let kind = match at.extension().and_then(|e| e.to_str()) {
            Some("html") => "text/html",
            Some("js") => "text/javascript",
            Some("wasm") => "application/wasm",
            _ => "application/octet-stream",
        };
        match (file.contains(".."), std::fs::read(&at)) {
            (false, Ok(bytes)) => ("200 OK", kind, bytes),
            _ => ("404 Not Found", "text/plain", Vec::new()),
        }
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        answer.len()
    );
    let _ = stream.write_all(&answer);
}

/// What the test waits to hear of a page.
#[derive(Default, Debug)]
struct Page {
    connected: bool,
    /// Its own tracks' ids: microphone, camera.
    tracks: Option<(String, String)>,
    /// The other side's tracks' ids as it heard them.
    audio: Option<String>,
    video: Option<String>,
    channel: Option<String>,
    echoes: Vec<String>,
    loudest: f32,
    /// The size of the other side's pictures and how many came.
    seen: Option<(String, u64)>,
    lit: bool,
    video_ended: bool,
    stopped: bool,
    rtt: bool,
    codecs: String,
}

impl Page {
    fn take(&mut self, body: &str) {
        let mut words = body.split_whitespace();
        match words.next() {
            Some("state") => self.connected |= body == "state Connected",
            Some("tracks") => {
                let ids: Vec<&str> = words.collect();
                self.tracks = Some((ids[0].to_owned(), ids[1].to_owned()));
            }
            Some("audio") => self.audio = words.nth(1).map(str::to_owned),
            Some("video") => self.video = words.nth(1).map(str::to_owned),
            Some("channel") => self.channel = Some(words.collect::<Vec<_>>().join(" ")),
            Some("echo") => self.echoes.push(words.collect::<Vec<_>>().join(" ")),
            Some("heard") => {
                let level: f32 = words.next().and_then(|w| w.parse().ok()).unwrap_or(0.0);
                self.loudest = self.loudest.max(level);
            }
            Some("seen") => {
                let words: Vec<&str> = words.collect();
                let frames = words[2].parse().unwrap_or(0);
                if words[0] != "0x0" {
                    self.seen = Some((words[0].to_owned(), frames));
                }
                self.lit |= words[1] == "true";
                self.video_ended = words[3] == "true";
            }
            Some("stopped") => self.stopped = true,
            Some("stats") => {
                let words: Vec<&str> = words.collect();
                self.rtt |= words[0] == "true";
                if let Some(codecs) = words.get(1) {
                    self.codecs = (*codecs).to_owned();
                }
            }
            _ => {}
        }
    }

    fn sees(&self) -> bool {
        self.lit && self.seen.as_ref().is_some_and(|(_, frames)| *frames > 10)
    }
}

/// Opens Chrome on each of `pages`, the server routing their signaling.
fn open(pages: &[(&str, &str)]) -> Option<(Server, Vec<Chrome>)> {
    let (Some(dir), Some(chrome)) = (page(), Chrome::find()) else {
        eprintln!("no page or no Chrome here: passed over");
        return None;
    };
    let names: Vec<&str> = pages.iter().map(|(name, _)| *name).collect();
    let server = Server::start(dir, &names);
    let browsers = pages
        .iter()
        .map(|(_, query)| Chrome::open(&chrome, &server.url(query)))
        .collect();
    Some((server, browsers))
}

#[test]
fn two_pages_call_each_other() {
    let Some((server, _browsers)) = open(&[("a", "?me=a&to=b&offer"), ("b", "?me=b&to=a")]) else {
        return;
    };
    let mut pages: HashMap<String, Page> = HashMap::new();
    let mut stopping = false;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let told = server.next(deadline, || {
            format!("the pages to call each other: {pages:?}")
        });
        if told.kind == "report" {
            pages.entry(told.from).or_default().take(&told.body);
        }
        let (a, b) = (&pages.get("a"), &pages.get("b"));
        let (Some(a), Some(b)) = (a, b) else {
            continue;
        };
        let called = a.connected
            && b.connected
            && a.echoes.len() >= 2
            && a.sees()
            && b.sees()
            && a.loudest > 0.01
            && b.loudest > 0.01
            && a.rtt;
        // Once each sees the other, a stops its camera, for b to see it end.
        if called && !stopping {
            server.tell("a", "stop", "");
            stopping = true;
        }
        if called && b.stopped_seen() {
            break;
        }
    }
    let (a, b) = (&pages["a"], &pages["b"]);
    eprintln!("a: {a:?}\nb: {b:?}");
    assert_eq!(a.echoes, ["hello", "102400 bytes true"]);
    assert_eq!(b.channel.as_deref(), Some("chat Ordered"));
    // Each side knows the other's tracks by the ids they were sent with.
    let (a_mic, a_camera) = a.tracks.clone().unwrap();
    let (b_mic, b_camera) = b.tracks.clone().unwrap();
    assert_eq!(a.audio.as_deref(), Some(b_mic.as_str()));
    assert_eq!(a.video.as_deref(), Some(b_camera.as_str()));
    assert_eq!(b.audio.as_deref(), Some(a_mic.as_str()));
    assert_eq!(b.video.as_deref(), Some(a_camera.as_str()));
    assert!(a.codecs.contains("audio/opus"), "{}", a.codecs);
    // Browsers both send AV1, the best codec, as the crate asks of them.
    assert!(a.codecs.contains("video/av1"), "{}", a.codecs);
    for page in ["a", "b"] {
        server.tell(page, "close", "");
    }
}

impl Page {
    /// Whether the other side's camera, stopped, ended here.
    fn stopped_seen(&self) -> bool {
        self.video_ended
    }
}

/// Runs `future` on this thread, within `within`.
fn block_on<F: Future>(future: F, within: Duration) -> Option<F::Output> {
    common::block_on(future, within)
}

fn wait<F: Future>(future: F) -> F::Output {
    block_on(future, Duration::from_secs(20)).expect("timed out")
}

/// Takes the call's events on a thread of its own, for the test to read
/// beside the pages' reports.
fn events(peer: &Peer) -> mpsc::Receiver<Event> {
    let (tell, heard) = mpsc::channel();
    let peer = peer.clone();
    std::thread::spawn(move || {
        struct Unpark(std::thread::Thread);
        impl Wake for Unpark {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
        }
        let waker = Waker::from(Arc::new(Unpark(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        loop {
            let mut next = pin!(peer.next_event());
            let event = loop {
                if let Poll::Ready(event) = next.as_mut().poll(&mut cx) {
                    break event;
                }
                std::thread::park();
            };
            let Some(event) = event else {
                return;
            };
            if tell.send(event).is_err() {
                return;
            }
        }
    });
    heard
}

/// A native peer calling a page, or answering it where `page_offers`.
fn native_call(page_offers: bool) {
    let query = if page_offers {
        "?me=p&to=n&offer"
    } else {
        "?me=p&to=n"
    };
    let Some((server, _browsers)) = open(&[("p", query)]) else {
        return;
    };
    viso_rtc::testing::play_on_device(false);
    let peer = Peer::new(Default::default()).unwrap();
    let calls = events(&peer);
    let chat = (!page_offers).then(|| peer.open_channel("echo", Delivery::Ordered).unwrap());
    // Added before the page's offer comes, the tracks go on its sections.
    let voice = peer.add_audio(AudioSource::Samples).unwrap();
    let film = peer.add_video(VideoInput::Pictures).unwrap();
    let ours = (voice.track_id(), film.track_id());
    if !page_offers {
        server.tell("p", "offer", &wait(peer.create_offer()).unwrap());
    }

    let stop = Arc::new(AtomicBool::new(false));
    let sending = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            const W: u32 = 640;
            const H: u32 = 360;
            let start = Instant::now();
            let (mut y, mut uv) = (Vec::new(), Vec::new());
            let mut block = vec![0.0f32; 480];
            let mut k = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                for (i, x) in block.iter_mut().enumerate() {
                    let t = (k as usize * 480 + i) as f32 / 48_000.0;
                    *x = 0.3 * (std::f32::consts::TAU * 660.0 * t).sin();
                }
                voice.push(&block, 48_000);
                if k.is_multiple_of(3) {
                    viso_video::mock::planes((k / 3) as u32, W, H, false, &mut y, &mut uv);
                    film.push(VideoFrame {
                        width: W,
                        height: H,
                        pixels: Pixels::Nv12 {
                            y: &y,
                            y_stride: W as usize,
                            uv: &uv,
                            uv_stride: W as usize,
                            matrix: Matrix::Bt709,
                            full_range: false,
                        },
                        time: Duration::from_millis(10 * k),
                    });
                }
                k += 1;
            }
        })
    };

    let mut page = Page::default();
    let mut heard: Option<RemoteAudio> = None;
    let mut seen: Option<RemoteVideo> = None;
    let mut theirs = None;
    let mut connected = false;
    let mut echoed = false;
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        while let Ok(event) = calls.try_recv() {
            match event {
                Event::Candidate(candidate) => server.tell("p", "candidate", &candidate),
                Event::State(State::Connected) => connected = true,
                Event::Channel(channel) => theirs = Some(channel),
                Event::Audio(audio) => heard = Some(audio),
                Event::Video(video) => seen = Some(video),
                Event::NegotiationNeeded => {
                    server.tell("p", "offer", &wait(peer.create_offer()).unwrap());
                }
                _ => {}
            }
        }
        if let Some(chat) = chat.as_ref().filter(|_| connected && !echoed) {
            wait(chat.send("ping")).unwrap();
            assert_eq!(wait(chat.receive()), Some(Message::Text("ping".into())));
            echoed = true;
        }
        if let Some(channel) = theirs.take() {
            // The page's channel, echoed here: the page tells what comes back.
            std::thread::spawn(move || {
                while let Some(message) = wait(channel.receive()) {
                    if wait(channel.send(message)).is_err() {
                        return;
                    }
                }
            });
        }
        if connected
            && (page_offers || echoed)
            && page.sees()
            && page.loudest > 0.01
            && heard.is_some()
            && seen.is_some()
            && (!page_offers || page.echoes.len() >= 2)
        {
            break;
        }
        let Some(told) = (match server.told.recv_timeout(Duration::from_millis(20)) {
            Ok(told) => Some(told),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(error) => panic!("{error}"),
        }) else {
            assert!(Instant::now() < deadline, "timed out: {page:?}");
            continue;
        };
        match told.kind.as_str() {
            "report" if told.body.starts_with("error") => panic!("the page failed: {}", told.body),
            "report" => page.take(&told.body),
            "offer" => {
                let answer = wait(peer.accept_offer(&told.body)).unwrap();
                server.tell("p", "answer", &answer);
            }
            "answer" => wait(peer.accept_answer(&told.body)).unwrap(),
            "candidate" => peer.add_candidate(&told.body).unwrap(),
            "negotiate" => server.tell("p", "offer", &wait(peer.create_offer()).unwrap()),
            _ => {}
        }
    }

    // What the page sends is heard and decoded here.
    let (heard, seen) = (heard.unwrap(), seen.unwrap());
    let start = Instant::now();
    let mut block = [0.0f32; 480];
    let mut loudest = 0.0f32;
    let mut shown = 0;
    for k in 0..300u64 {
        let due = start + Duration::from_millis(10 * k);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        heard.read(&mut block);
        loudest = block.iter().fold(loudest, |m, x| m.max(x.abs()));
        seen.frame(|_| shown += 1);
    }
    stop.store(true, Ordering::Relaxed);
    sending.join().unwrap();
    eprintln!("page: {page:?}");
    eprintln!(
        "heard here {loudest} {:?}; shown {shown} {:?}",
        heard.stats(),
        seen.stats()
    );
    assert!(heard.stats().decoded > 100, "{:?}", heard.stats());
    assert!(
        loudest > 0.01,
        "the page's microphone was not heard: {loudest}"
    );
    assert!(shown > 20, "{shown} of the page's pictures shown");
    // Sent at a size the path carries, 640 × 360 or less.
    let size = &page.seen.as_ref().unwrap().0;
    let (w, h) = size.split_once('x').unwrap();
    let (w, h): (u32, u32) = (w.parse().unwrap(), h.parse().unwrap());
    assert!((320..=640).contains(&w) && w * 9 == h * 16, "{size}");
    // Each side knows the other's tracks by the ids they were sent with.
    assert_eq!(page.audio.as_ref(), Some(&ours.0), "{page:?}");
    assert_eq!(page.video.as_ref(), Some(&ours.1), "{page:?}");
    let (page_mic, page_camera) = page.tracks.clone().unwrap();
    assert_eq!(heard.track_id(), page_mic);
    assert_eq!(seen.track_id(), page_camera);
    if page_offers {
        assert_eq!(page.echoes, ["hello", "102400 bytes true"]);
    }
    // Each side sends the best codec the other takes that it can send:
    // the page AV1 where this side decodes it.
    let here = peer.stats().codecs;
    eprintln!("codecs here {here:?}, at the page {}", page.codecs);
    for codec in here.iter().filter(|c| c.starts_with("video/")) {
        assert!(
            page.codecs.contains(codec.as_str()),
            "{here:?} {}",
            page.codecs
        );
    }
    if viso_video::support(viso_video::Codec::Av1).decode.is_some() {
        assert!(here.iter().any(|c| c == "video/av1"), "{here:?}");
    }
    server.tell("p", "close", "");
    peer.close();
}

#[test]
fn a_native_peer_calls_a_page() {
    native_call(false);
}

#[test]
fn a_page_calls_a_native_peer() {
    native_call(true);
}
