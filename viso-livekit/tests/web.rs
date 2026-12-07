//! A room shared with the crate itself in the browser: the `web_room`
//! example, built for `wasm32-unknown-unknown` and its glue made by the
//! `wasm-bindgen` CLI, joins from headless Chrome, a native participant
//! beside it. Passed over where there is no LiveKit server, no Chrome, no
//! `wasm-bindgen` or no wasm target.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::future::Future;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, mpsc};
use std::task::Poll;
use std::time::{Duration, Instant};

use common::chrome::Chrome;
use common::{Server, within};
use viso_livekit::{DataOptions, PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions};
use viso_rtc::{AudioSource, Matrix, Pixels, RemoteAudio, RemoteVideo, VideoFrame, VideoInput};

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
        .args(["build", "--example", "web_room", "--target"])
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
    let out = tmp.join("web-room");
    let _ = std::fs::remove_dir_all(&out);
    let bound = Command::new("wasm-bindgen")
        .args(["--target", "web", "--no-typescript", "--out-dir"])
        .arg(&out)
        .arg(target.join("wasm32-unknown-unknown/debug/examples/web_room.wasm"))
        .status()
        .expect("wasm-bindgen runs");
    assert!(bound.success(), "wasm-bindgen failed");
    std::fs::write(
        out.join("index.html"),
        r#"<!doctype html><meta charset="utf-8"><script type="module">
import init from "./web_room.js";
init();
</script>"#,
    )
    .unwrap();
    Some(out)
}

/// The page's files, and what it tells, on a server of the test's.
fn serve(dir: &'static Path, told: mpsc::Sender<(String, String)>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let told = told.clone();
            std::thread::spawn(move || answer(stream, dir, &told));
        }
    });
    port
}

fn answer(stream: TcpStream, dir: &Path, told: &mpsc::Sender<(String, String)>) {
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
    let (status, kind, content): (&str, &str, Vec<u8>) = if path == "/send" {
        let body = String::from_utf8_lossy(&body).into_owned();
        let (kind, rest) = body.split_once('\n').unwrap_or((&body, ""));
        let _ = told.send((kind.to_owned(), rest.to_owned()));
        ("200 OK", "text/plain", Vec::new())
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
        content.len()
    );
    let _ = stream.write_all(&content);
}

/// `future`'s output, where it comes within a moment.
fn soon<T>(future: impl Future<Output = T>) -> Option<T> {
    viso_net::block_on(async {
        let mut future = std::pin::pin!(future);
        let mut timer = std::pin::pin!(viso_net::sleep(Duration::from_millis(100)));
        std::future::poll_fn(|cx| {
            if let Poll::Ready(out) = future.as_mut().poll(cx) {
                return Poll::Ready(Some(out));
            }
            if timer.as_mut().poll(cx).is_ready() {
                return Poll::Ready(None);
            }
            Poll::Pending
        })
        .await
    })
}

/// What the test waits to hear of the page.
#[derive(Default, Debug)]
struct Page {
    published: bool,
    subscribed: Vec<String>,
    data: Vec<String>,
    loudest: f32,
    seen: Option<(String, u64)>,
    lit: bool,
}

impl Page {
    fn take(&mut self, kind: &str, body: &str) {
        match kind {
            "error" => panic!("the page failed: {body}"),
            "published" => self.published = true,
            "subscribed" => self.subscribed.push(body.to_owned()),
            "data" => self.data.push(body.to_owned()),
            "heard" => self.loudest = self.loudest.max(body.parse().unwrap_or(0.0)),
            "seen" => {
                let words: Vec<&str> = body.split_whitespace().collect();
                self.lit |= words[1] == "true";
                self.seen = Some((words[0].to_owned(), words[2].parse().unwrap_or(0)));
            }
            _ => {}
        }
    }

    fn done(&self) -> bool {
        self.published
            && self.subscribed.len() >= 2
            && !self.data.is_empty()
            && self.loudest > 0.01
            && self.lit
            && self.seen.as_ref().is_some_and(|(_, frames)| *frames > 10)
    }
}

#[test]
fn a_room_is_shared_with_a_page_of_the_crates_own() {
    let Some(server) = Server::start() else {
        return;
    };
    let (Some(dir), Some(chrome)) = (page(), Chrome::find()) else {
        eprintln!("no page or no Chrome here: passed over");
        return;
    };
    viso_rtc::testing::play_on_device(false);
    let ada = within(
        10,
        Room::connect(
            &server.url,
            &server.token("web", "ada"),
            RoomOptions::default(),
        ),
    )
    .unwrap();
    let voice = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default()),
    )
    .unwrap();
    let film = within(
        10,
        ada.publish_video(VideoInput::Pictures, PublishOptions::default()),
    )
    .unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let sending = {
        let stop = stop.clone();
        let (audio, video) = (voice.audio().clone(), film.video().clone());
        std::thread::spawn(move || {
            const W: u32 = 640;
            const H: u32 = 360;
            let uv = vec![128u8; (W * H / 2) as usize];
            let start = Instant::now();
            let mut tone = [0.0f32; 480];
            let mut k = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                for (i, x) in tone.iter_mut().enumerate() {
                    let t = (k as usize * 480 + i) as f32 / 48_000.0;
                    *x = 0.3 * (std::f32::consts::TAU * 440.0 * t).sin();
                }
                audio.push(&tone, 48_000);
                if k.is_multiple_of(3) {
                    // A bar crossing the picture, for each to differ.
                    let y: Vec<u8> = (0..W * H)
                        .map(|i| if (i % W + k as u32) % W < 40 { 220 } else { 90 })
                        .map(|v| v as u8)
                        .collect();
                    video.push(VideoFrame {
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

    let (tell, told) = mpsc::channel();
    let port = serve(dir, tell);
    let signal_port = server.url.rsplit(':').next().unwrap().to_owned();
    let token = server.token("web", "page");
    let _browser = Chrome::open(
        &chrome,
        &format!("http://127.0.0.1:{port}/?port={signal_port}&token={token}"),
    );

    // The page's tracks come here, and its greeting; this side's go to it.
    let mut heard: Option<RemoteAudio> = None;
    let mut seen: Option<RemoteVideo> = None;
    let mut greeted = false;
    let mut page = Page::default();
    let deadline = Instant::now() + Duration::from_secs(60);
    while !(page.done() && heard.is_some() && seen.is_some() && greeted) {
        assert!(
            Instant::now() < deadline,
            "timed out: {page:?}; heard {}, seen {}, greeted {greeted}",
            heard.is_some(),
            seen.is_some()
        );
        while let Ok((kind, body)) = told.try_recv() {
            page.take(&kind, &body);
            if kind == "published" {
                within(10, ada.send_data("hello from ada", DataOptions::default())).unwrap();
            }
        }
        let Some(event) = soon(ada.next_event()) else {
            continue;
        };
        match event {
            Some(RoomEvent::TrackSubscribed {
                participant, track, ..
            }) => {
                assert_eq!(participant.identity, "page");
                match track {
                    RemoteTrack::Audio(audio) => heard = Some(audio),
                    RemoteTrack::Video(video) => seen = Some(video),
                    _ => {}
                }
            }
            Some(RoomEvent::Data(message)) => {
                assert_eq!(message.from.as_deref(), Some("page"));
                assert_eq!(message.payload, b"hello from the page");
                greeted = true;
            }
            Some(_) => {}
            None => panic!("the room was left"),
        }
    }

    // What the page sends is heard and decoded here.
    let (heard, seen) = (heard.unwrap(), seen.unwrap());
    let start = Instant::now();
    let mut block = [0.0f32; 480];
    let mut loudest = 0.0f32;
    for k in 0..300u64 {
        let due = start + Duration::from_millis(10 * k);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        heard.read(&mut block);
        loudest = block.iter().fold(loudest, |m, x| m.max(x.abs()));
    }
    stop.store(true, Ordering::Relaxed);
    sending.join().unwrap();
    eprintln!("page: {page:?}");
    eprintln!(
        "heard here {loudest} {:?}; seen {:?}",
        heard.stats(),
        seen.stats()
    );
    assert!(
        loudest > 0.01,
        "the page's microphone was not heard: {loudest}"
    );
    assert!(seen.stats().frames > 20, "{:?}", seen.stats());
    assert_eq!(page.data, ["ada hello from ada"]);
    let mut subscribed = page.subscribed.clone();
    subscribed.sort();
    assert_eq!(subscribed, ["ada audio", "ada video"]);
}
