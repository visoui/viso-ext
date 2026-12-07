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

use viso_rtc::{
    AudioSource, DataChannel, Delivery, Event, LocalAudio, LocalVideo, Matrix, Message, Peer,
    Pixels, RemoteAudio, RemoteVideo, State, VideoFrame, VideoInput,
};

const PAGE: &str = r#"<!doctype html><meta charset="utf-8"><script>
const params = new URLSearchParams(location.search);
const mode = params.get("mode");
const pc = new RTCPeerConnection();
// With `voice`, the page sends a 440 Hz tone and tells what it hears.
let ctx, spoke = false;
const context = () => (ctx ??= new AudioContext({ sampleRate: 48000 }));
const speak = async () => {
  spoke = true;
  const ctx = context();
  await ctx.resume();
  const tone = ctx.createOscillator();
  tone.frequency.value = 440;
  const gain = ctx.createGain();
  gain.gain.value = 0.3;
  const out = ctx.createMediaStreamDestination();
  tone.connect(gain).connect(out);
  tone.start();
  pc.addTrack(out.stream.getAudioTracks()[0], out.stream);
};
// With `video`, the page sends its fake camera and tells what it decodes.
let filmed = false;
const film = async () => {
  filmed = true;
  const stream = await navigator.mediaDevices.getUserMedia({ video: { width: 640, height: 360 } });
  pc.addTrack(stream.getVideoTracks()[0], stream);
};
pc.ontrack = (e) => {
  send("track", e.track.kind);
  const stream = new MediaStream([e.track]);
  if (e.track.kind === "video") {
    const element = document.createElement("video");
    element.muted = true;
    element.srcObject = stream;
    document.body.append(element);
    element.play().catch((err) => send("error", "play: " + err));
    setInterval(async () => {
      const stats = await pc.getStats();
      stats.forEach((s) => {
        if (s.type === "inbound-rtp" && s.kind === "video") {
          const codec = stats.get(s.codecId)?.mimeType ?? "";
          send("decoded", `${s.framesDecoded ?? 0} ${s.frameWidth ?? 0}x${s.frameHeight ?? 0} ${codec} ${s.pliCount ?? 0}`);
        }
      });
    }, 250);
    return;
  }
  const element = new Audio();
  element.srcObject = stream;
  element.play().catch((err) => send("error", "play: " + err));
  const ctx = context();
  const analyser = ctx.createAnalyser();
  analyser.fftSize = 8192;
  ctx.createMediaStreamSource(stream).connect(analyser);
  const bins = new Float32Array(analyser.frequencyBinCount);
  setInterval(async () => {
    analyser.getFloatFrequencyData(bins);
    let peak = 1;
    for (let i = 1; i < bins.length; i++) if (bins[i] > bins[peak]) peak = i;
    let level = 0;
    (await pc.getStats()).forEach((s) => {
      if (s.type === "inbound-rtp" && s.kind === "audio") level = s.audioLevel ?? 0;
    });
    send("heard", (peak * ctx.sampleRate / analyser.fftSize).toFixed(1) + " " + level);
  }, 250);
};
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
  if (params.has("voice") && mode === "offer") await speak();
  if (params.has("video") && mode === "offer") await film();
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
        if (params.has("voice") && !spoke) await speak();
        if (params.has("video") && !filmed) await film();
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
                // Its sound starting by itself, and silent.
                "--autoplay-policy=no-user-gesture-required",
                "--mute-audio",
                // A camera of its own, there without asking.
                "--use-fake-device-for-media-stream",
                "--use-fake-ui-for-media-stream",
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
        Session::open_with(page_offers, "")
    }

    /// A call with a page that sends its voice and tells what it hears,
    /// with `&voice` among `options`, and its camera and what it decodes,
    /// with `&video`.
    fn open_with(page_offers: bool, options: &str) -> Option<Session> {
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
            &format!("http://127.0.0.1:{}/?mode={mode}{options}", server.port),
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
                        let answer = block_on(self.peer.accept_offer(body)).unwrap();
                        self.server.tell("answer", &answer);
                    }
                    "answer" => block_on(self.peer.accept_answer(body)).unwrap(),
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
        .tell("offer", &block_on(session.peer.create_offer()).unwrap());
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

/// Sends a 660 Hz tone on `ours` as a microphone would, until the page
/// hears it; reads what the page sends meanwhile, its 440 Hz tone heard
/// here.
fn voices(session: &Session, ours: LocalAudio) {
    use std::f32::consts::TAU;
    const RATE: usize = 48_000;
    const BLOCK: usize = RATE / 100;
    let mut theirs: Option<RemoteAudio> = None;
    let mut connected = false;
    session.until("the call and the page's voice", |heard| {
        match heard {
            Heard::Call(Event::Audio(audio)) => theirs = Some(audio.clone()),
            Heard::Call(Event::State(State::Connected)) => connected = true,
            _ => {}
        }
        connected && theirs.is_some()
    });
    let theirs = theirs.unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let speaking = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut block = vec![0.0f32; BLOCK];
            let mut k = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                for (i, x) in block.iter_mut().enumerate() {
                    *x = 0.3 * (TAU * 660.0 * (k * BLOCK + i) as f32 / RATE as f32).sin();
                }
                k += 1;
                let due = start + Duration::from_millis(10 * k as u64);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                ours.push(&block, RATE as u32);
            }
        })
    };
    let listening = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut heard = Vec::new();
            let mut block = vec![0.0f32; BLOCK];
            let mut k = 0;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let due = start + Duration::from_millis(10 * k as u64);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                theirs.read(&mut block);
                heard.extend_from_slice(&block);
                k += 1;
            }
            (heard, theirs.stats())
        })
    };
    session.until("the page to hear the tone", |heard| {
        let Heard::Page(kind, body) = heard else {
            return false;
        };
        if kind != "heard" {
            return false;
        }
        let mut words = body
            .split_whitespace()
            .map(|w| w.parse::<f32>().unwrap_or(0.0));
        let (hz, level) = (words.next().unwrap_or(0.0), words.next().unwrap_or(0.0));
        (650.0..670.0).contains(&hz) && level > 0.01
    });
    // A second more of the page's tone, to hear here.
    std::thread::sleep(Duration::from_secs(1));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    speaking.join().unwrap();
    let (heard, stats) = listening.join().unwrap();
    assert!(stats.decoded > 25, "{stats:?}");
    let last = &heard[heard.len().saturating_sub(RATE / 2)..];
    let coeff = 2.0 * (TAU * 440.0 / RATE as f32).cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for &x in last {
        let s = x + coeff * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - coeff * s1 * s2;
    let energy: f32 = last.iter().map(|x| x * x).sum();
    let share = 2.0 * power / (last.len() as f32 * energy);
    assert!(share > 0.5, "the page's tone is {share} of what was heard");
}

#[test]
fn a_page_answers_with_its_voice() {
    let Some(session) = Session::open_with(false, "&voice") else {
        return;
    };
    viso_rtc::testing::play_on_device(false);
    let ours = session.peer.add_audio(AudioSource::Samples).unwrap();
    session
        .server
        .tell("offer", &block_on(session.peer.create_offer()).unwrap());
    voices(&session, ours);
    session.peer.close();
}

#[test]
fn a_page_offers_its_voice() {
    viso_rtc::testing::play_on_device(false);
    let Some(session) = Session::open_with(true, "&voice") else {
        return;
    };
    // Added before the page's offer comes, the track goes on its section.
    let ours = session.peer.add_audio(AudioSource::Samples).unwrap();
    voices(&session, ours);
    session.peer.close();
}

/// Sends the test pattern on `ours`, 30 pictures a second, until the page
/// decoded a second of them, at their size and as H.264; decodes the
/// page's camera meanwhile.
fn pictures(session: &Session, ours: LocalVideo) {
    const W: u32 = 640;
    const H: u32 = 360;
    let mut theirs: Option<RemoteVideo> = None;
    let mut connected = false;
    session.until("the call and the page's camera", |heard| {
        match heard {
            Heard::Call(Event::Video(video)) => theirs = Some(video.clone()),
            Heard::Call(Event::State(State::Connected)) => connected = true,
            _ => {}
        }
        connected && theirs.is_some()
    });
    let theirs = theirs.unwrap();
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let filming = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let (mut y, mut uv) = (Vec::new(), Vec::new());
            let mut n = 0u32;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                let at = Duration::from_micros(u64::from(n) * 1_000_000 / 30);
                std::thread::sleep((start + at).saturating_duration_since(Instant::now()));
                viso_video::mock::planes(n, W, H, false, &mut y, &mut uv);
                ours.push(VideoFrame {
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
                    time: at,
                });
                n += 1;
            }
            ours.stats()
        })
    };
    let watching = {
        let stop = stop.clone();
        std::thread::spawn(move || {
            let mut shown = 0;
            let mut size = None;
            while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                theirs.frame(|frame| {
                    shown += 1;
                    size = Some((frame.width, frame.height));
                });
                std::thread::sleep(Duration::from_millis(5));
            }
            (shown, size, theirs.stats())
        })
    };
    let mut decoded = String::new();
    session.until("the page to decode a second of pictures", |heard| {
        let Heard::Page(kind, body) = heard else {
            return false;
        };
        if kind != "decoded" {
            return false;
        }
        decoded = body.clone();
        let frames: u32 = body
            .split_whitespace()
            .next()
            .and_then(|w| w.parse().ok())
            .unwrap_or(0);
        frames >= 30
    });
    // A second more of the page's pictures, to decode here.
    std::thread::sleep(Duration::from_secs(1));
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    let sent = filming.join().unwrap();
    let (shown, size, received) = watching.join().unwrap();
    eprintln!("the page decoded: {decoded}; sent {sent:?}");
    eprintln!("shown here {shown}, {size:?}; received {received:?}");
    let words: Vec<&str> = decoded.split_whitespace().collect();
    assert_eq!(words[1], format!("{W}x{H}"), "{decoded}");
    assert_eq!(words[2], "video/H264", "{decoded}");
    assert!(shown >= 20, "{shown} of the page's pictures shown");
    assert!(received.frames >= 20, "{received:?}");
    let (w, h) = size.unwrap();
    assert!(w >= 320 && h >= 180, "{w}x{h}");
}

#[test]
fn a_page_answers_with_its_camera() {
    let Some(session) = Session::open_with(false, "&video") else {
        return;
    };
    let ours = session.peer.add_video(VideoInput::Pictures).unwrap();
    session
        .server
        .tell("offer", &block_on(session.peer.create_offer()).unwrap());
    pictures(&session, ours);
    session.peer.close();
}

#[test]
fn a_page_offers_its_camera() {
    let Some(session) = Session::open_with(true, "&video") else {
        return;
    };
    // Added before the page's offer comes, the track goes on its section.
    let ours = session.peer.add_video(VideoInput::Pictures).unwrap();
    pictures(&session, ours);
    session.peer.close();
}
