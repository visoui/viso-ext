//! A room shared with a browser: a page on LiveKit's own client for the
//! web, in headless Chrome, publishes its camera and microphone and echoes
//! data, and tells what it receives of this side's. Passed over where
//! there is no Chrome (`CHROME` names one where it is not looked for), no
//! LiveKit server, or no copy of the web client (`VISO_LIVEKIT_JS` names
//! one, else it is fetched once and kept with the tests' build).

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use common::{Server, within};
use viso_livekit::{DataOptions, PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions};
use viso_rtc::{AudioSource, Matrix, Pixels, VideoFrame, VideoInput};

const CLIENT_VERSION: &str = "2.26.2";

const PAGE: &str = r#"<!doctype html><meta charset="utf-8">
<script src="/livekit-client.umd.js"></script><script>
const params = new URLSearchParams(location.search);
const send = (kind, body) => fetch("/send", { method: "POST", body: kind + "\n" + (body ?? "") });
window.onerror = (m) => send("error", String(m));
const LK = LivekitClient;
(async () => {
  try {
    const room = new LK.Room({
      adaptiveStream: false,
      dynacast: false,
      publishDefaults: { videoCodec: "h264", backupCodec: false, simulcast: params.has("simulcast") },
    });
    room.on(LK.RoomEvent.TrackSubscribed, (track, publication, participant) => {
      send("subscribed", track.kind + " " + participant.identity);
      const element = track.attach();
      document.body.append(element);
      if (track.kind === "video") {
        element.muted = true;
        let frames = 0;
        const count = () => { frames++; element.requestVideoFrameCallback(count); };
        element.requestVideoFrameCallback(count);
        setInterval(() => send("frames", `${frames} ${element.videoWidth}x${element.videoHeight}`), 250);
      } else {
        setInterval(async () => {
          let level = 0;
          (await track.receiver.getStats()).forEach((s) => {
            if (s.type === "inbound-rtp") level = s.audioLevel ?? 0;
          });
          send("level", String(level));
        }, 250);
      }
    });
    room.on(LK.RoomEvent.DataReceived, (payload, participant, kind, topic) => {
      room.localParticipant.publishData(payload, { reliable: true, topic: "echo" });
    });
    room.on(LK.RoomEvent.Disconnected, (reason) => send("disconnected", String(reason)));
    await room.connect(params.get("url"), params.get("token"));
    send("connected", room.localParticipant.sid);
    await room.localParticipant.setMicrophoneEnabled(true);
    await room.localParticipant.setCameraEnabled(true, { resolution: { width: 640, height: 360 } });
    send("published", "");
  } catch (e) {
    send("error", String((e && e.stack) || e));
  }
})();
</script>"#;

/// LiveKit's client for the web, as one script.
fn web_client() -> Option<Vec<u8>> {
    if let Some(path) = std::env::var_os("VISO_LIVEKIT_JS") {
        return std::fs::read(path).ok();
    }
    let kept =
        Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("livekit-client-{CLIENT_VERSION}.js"));
    if let Ok(script) = std::fs::read(&kept) {
        return Some(script);
    }
    let url = format!(
        "https://cdn.jsdelivr.net/npm/livekit-client@{CLIENT_VERSION}/dist/livekit-client.umd.js"
    );
    let client = viso_net::Client::new();
    let fetched = within(60, async {
        let response = client.get(&url).send().await.ok()?;
        response.bytes().await.ok()
    });
    let script = fetched.filter(|s| !s.is_empty())?;
    let _ = std::fs::write(&kept, &script);
    Some(script)
}

/// The page and its script, and what the page tells, on a server of the
/// test's.
fn serve(script: Vec<u8>, told: mpsc::Sender<(String, String)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = Arc::new(script);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (script, told) = (script.clone(), told.clone());
            std::thread::spawn(move || answer(stream, &script, &told));
        }
    });
    port
}

fn answer(stream: TcpStream, script: &[u8], told: &mpsc::Sender<(String, String)>) {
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
    let (kind, content): (&str, &[u8]) = if path == "/send" {
        let body = String::from_utf8_lossy(&body).into_owned();
        let (kind, rest) = body.split_once('\n').unwrap_or((&body, ""));
        let _ = told.send((kind.to_owned(), rest.to_owned()));
        ("text/plain", b"")
    } else if path == "/livekit-client.umd.js" {
        ("text/javascript", script)
    } else {
        ("text/html", PAGE.as_bytes())
    };
    let mut stream = stream;
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        content.len()
    );
    let _ = stream.write_all(content);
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

    fn open(binary: &Path, url: &str) -> Chrome {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let profile =
            std::env::temp_dir().join(format!("viso-livekit-chrome-{}-{run}", std::process::id()));
        let child = Command::new(binary)
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--disable-extensions",
                "--disable-features=WebRtcHideLocalIpsWithMdns",
                "--autoplay-policy=no-user-gesture-required",
                "--mute-audio",
                // A camera and a microphone of its own, there without
                // asking.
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

/// What the page tells next of the kind `kind`, within `seconds`; fails on
/// an error of the page's.
fn told(page: &mpsc::Receiver<(String, String)>, kind: &str, seconds: u64) -> String {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let (got, body) = page
            .recv_timeout(left)
            .unwrap_or_else(|_| panic!("the page told no {kind}"));
        assert_ne!(got, "error", "the page: {body}");
        if got == kind {
            return body;
        }
    }
}

/// The first event of `room`'s that `pick` takes, within `seconds`.
fn until<T>(room: &Room, seconds: u64, mut pick: impl FnMut(RoomEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs() + 1;
        let event = within(left, room.next_event()).expect("the room was left");
        if let Some(picked) = pick(event) {
            return picked;
        }
    }
}

fn a_room_with_the_web_client(simulcast: bool) {
    let Some(chrome) = Chrome::find() else {
        eprintln!("no Chrome: skipped");
        return;
    };
    let Some(server) = Server::start() else {
        return;
    };
    let Some(script) = web_client() else {
        eprintln!("no copy of LiveKit's web client: skipped");
        return;
    };
    viso_rtc::testing::set_interfaces(Some(vec![Ipv4Addr::LOCALHOST.into()]));
    viso_rtc::testing::play_on_device(false);
    let options = RoomOptions::default().ice_servers(Vec::new());
    let ada = within(
        20,
        Room::connect(&server.url, &server.token("web", "ada"), options),
    )
    .unwrap();
    let mic = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default()),
    )
    .unwrap();
    let camera = within(
        10,
        ada.publish_video(VideoInput::Pictures, PublishOptions::default()),
    )
    .unwrap();
    let (audio, video) = (mic.audio().clone(), camera.video().clone());
    let filming = std::thread::spawn(move || {
        let (w, h) = (640u32, 360u32);
        let uv = vec![128u8; (w * h / 2) as usize];
        let start = Instant::now();
        let mut tone = vec![0.0f32; 480];
        for k in 0..3000u32 {
            let due = start + Duration::from_millis(10 * u64::from(k));
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            for (i, x) in tone.iter_mut().enumerate() {
                let t = (k as usize * 480 + i) as f32 / 48_000.0;
                *x = 0.3 * (std::f32::consts::TAU * 440.0 * t).sin();
            }
            audio.push(&tone, 48_000);
            if k % 3 == 0 {
                // A bar crossing the picture, for each to differ.
                let y: Vec<u8> = (0..w * h)
                    .map(|i| if (i % w + k) % w < 40 { 220 } else { 60 })
                    .map(|v| v as u8)
                    .collect();
                video.push(VideoFrame {
                    width: w,
                    height: h,
                    pixels: Pixels::Nv12 {
                        y: &y,
                        y_stride: w as usize,
                        uv: &uv,
                        uv_stride: w as usize,
                        matrix: Matrix::Bt709,
                        full_range: false,
                    },
                    time: Duration::from_millis(10 * u64::from(k)),
                });
            }
        }
    });

    let (tell, page) = mpsc::channel();
    let port = serve(script, tell);
    let token = server.token("web", "page");
    let mut url = format!(
        "http://127.0.0.1:{port}/?url={}&token={token}",
        server.url.replace(':', "%3A").replace('/', "%2F")
    );
    if simulcast {
        url.push_str("&simulcast");
    }
    let _browser = Chrome::open(&chrome, &url);
    told(&page, "connected", 30);
    told(&page, "published", 30);

    // This side gets the page's camera and microphone.
    let (mut heard, mut seen) = (None, None);
    while heard.is_none() || seen.is_none() {
        until(&ada, 30, |event| match event {
            RoomEvent::TrackSubscribed {
                participant,
                publication,
                track,
            } => {
                assert_eq!(participant.identity, "page");
                match track {
                    RemoteTrack::Audio(audio) => heard = Some(audio),
                    RemoteTrack::Video(video) => seen = Some((publication.sid, video)),
                    _ => {}
                }
                Some(())
            }
            _ => None,
        });
    }
    let (heard, (video_sid, seen)) = (heard.unwrap(), seen.unwrap());
    let start = Instant::now();
    let mut block = [0.0f32; 480];
    for k in 0..300u64 {
        let due = start + Duration::from_millis(10 * k);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        heard.read(&mut block);
    }
    let sound = heard.stats();
    assert!(sound.decoded > 100, "{sound:?}");
    let pictures = seen.stats();
    assert!(pictures.frames > 30, "{pictures:?}");
    assert!(seen.size().is_some_and(|(w, _)| w > 0), "{pictures:?}");

    // Shown large, then small, a video sent in layers comes in the layer
    // that fits each: the page sends 640 × 360 and 320 × 180, and the
    // server may start on either.
    if simulcast {
        let sized = |fits: &dyn Fn(u32) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(15);
            while !seen.size().is_some_and(|(w, _)| fits(w)) {
                assert!(Instant::now() < deadline, "still {:?}", seen.size());
                std::thread::sleep(Duration::from_millis(100));
            }
        };
        ada.set_video_size(&video_sid, 1280, 720).unwrap();
        sized(&|w| w >= 640);
        ada.set_video_size(&video_sid, 160, 90).unwrap();
        sized(&|w| w < 640);
        ada.set_video_size(&video_sid, 0, 0).unwrap();
    }
    // Paused, no picture comes; resumed, they come again.
    ada.set_track_enabled(&video_sid, false).unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    let paused = seen.stats().frames;
    std::thread::sleep(Duration::from_secs(1));
    assert!(seen.stats().frames <= paused + 1, "{:?}", seen.stats());
    ada.set_track_enabled(&video_sid, true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while seen.stats().frames < paused + 15 {
        assert!(Instant::now() < deadline, "{:?}", seen.stats());
        std::thread::sleep(Duration::from_millis(100));
    }

    // And the page this side's.
    let frames = loop {
        let body = told(&page, "frames", 20);
        let frames: u32 = body.split(' ').next().unwrap().parse().unwrap();
        if frames > 30 {
            break body;
        }
    };
    assert!(frames.ends_with("640x360"), "{frames}");
    loop {
        let level: f32 = told(&page, "level", 20).parse().unwrap();
        if level > 0.05 {
            break;
        }
    }

    // Data goes there and back.
    within(10, ada.send_data(b"ping".to_vec(), DataOptions::default())).unwrap();
    let echo = until(&ada, 10, |event| match event {
        RoomEvent::Data(message) => Some(message),
        _ => None,
    });
    assert_eq!(echo.from.as_deref(), Some("page"));
    assert_eq!(echo.payload, b"ping");
    assert_eq!(echo.topic.as_deref(), Some("echo"));
    filming.join().unwrap();
    within(10, ada.disconnect());
}

#[test]
fn a_room_is_shared_with_the_web_client() {
    a_room_with_the_web_client(false);
}

#[test]
fn a_room_is_shared_with_the_web_client_sending_layers() {
    a_room_with_the_web_client(true);
}
