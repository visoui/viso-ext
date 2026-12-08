//! Calls carrying pictures between two sides in one process: each picture
//! arrives decoded and in order, a loss is repaired by a keyframe the
//! receiver asks for, and pictures are shown in step with the sound.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::f32::consts::TAU;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::{next, wait};
use viso_rtc::{
    AudioSource, Config, Event, LocalAudio, LocalVideo, Matrix, Peer, Pixels, RemoteAudio,
    RemoteVideo, State, VideoCodec, VideoFrame, VideoInput, VideoStats,
};
use viso_video::{Nv12, Transfer, YuvMatrix, mock};

const W: u32 = 640;
const H: u32 = 360;
const FPS: u32 = 30;
const RATE: usize = 48_000;
const BLOCK: usize = RATE / 100;

/// A call between two sides, each sending what it was set up to.
struct Film {
    peers: [Peer; 2],
    video: [Option<LocalVideo>; 2],
    /// What each side receives of the other's.
    seen: [Option<RemoteVideo>; 2],
    audio: [Option<LocalAudio>; 2],
    heard: [Option<RemoteAudio>; 2],
    /// The other tests' calls held off while this one is on.
    _alone: MutexGuard<'static, ()>,
}

/// Held by each call while it is on: what the tests measure is timed, and
/// calls coding and decoding side by side would take each other's time.
static ALONE: Mutex<()> = Mutex::new(());

/// Two sides on loopback, connected: those `sending` pictures each add
/// a track of them, from what it says, and of sound where `sound`; `map`
/// rewrites what one side, by its index, tells the other.
fn call(inputs: [Option<VideoInput>; 2], sound: bool, map: impl Fn(usize, &str) -> String) -> Film {
    call_in(&VideoCodec::ALL, inputs, sound, map)
}

/// [`call`], its pictures in `codecs` only.
fn call_in(
    codecs: &[VideoCodec],
    inputs: [Option<VideoInput>; 2],
    sound: bool,
    map: impl Fn(usize, &str) -> String,
) -> Film {
    let alone = ALONE.lock().unwrap_or_else(PoisonError::into_inner);
    let sending = inputs.map(|input| input.is_some());
    viso_rtc::testing::play_on_device(false);
    viso_rtc::testing::set_interfaces(Some(vec![std::net::Ipv4Addr::LOCALHOST.into()]));
    let config = || Config::default().video_codecs(codecs.iter().copied());
    let peers = [Peer::new(config()).unwrap(), Peer::new(config()).unwrap()];
    let video = [0, 1].map(|s| inputs[s].map(|input| peers[s].add_video(input).unwrap()));
    let audio = [0, 1]
        .map(|s| (sound && sending[s]).then(|| peers[s].add_audio(AudioSource::Samples).unwrap()));
    let offer = wait(peers[0].create_offer()).unwrap();
    assert!(offer.contains("m=video"), "{offer}");
    let answer = wait(peers[1].accept_offer(&map(0, &offer))).unwrap();
    assert!(answer.contains("m=video"), "{answer}");
    wait(peers[0].accept_answer(&map(1, &answer))).unwrap();
    let mut seen: [Option<RemoteVideo>; 2] = [None, None];
    let mut heard: [Option<RemoteAudio>; 2] = [None, None];
    let mut connected = [false; 2];
    // A side sending nothing still answers on the sections offered it,
    // so its tracks are told too, carrying nothing.
    let ready = |seen: &[Option<RemoteVideo>; 2], heard: &[Option<RemoteAudio>; 2]| {
        (0..2).all(|s| seen[s].is_some() || !sending[1 - s])
            && (0..2).all(|s| heard[s].is_some() || !(sound && sending[1 - s]))
    };
    while !(connected[0] && connected[1] && ready(&seen, &heard)) {
        let (side, event) = next(&peers, [false; 2]);
        match event.expect("a side ended") {
            Event::Candidate(candidate) => peers[1 - side]
                .add_candidate(&map(side, &candidate))
                .unwrap(),
            Event::State(state) => connected[side] = state == State::Connected,
            Event::Video(video) => {
                assert!(seen[side].is_none(), "a second track");
                seen[side] = Some(video);
            }
            Event::Audio(audio) => heard[side] = Some(audio),
            _ => {}
        }
    }
    Film {
        peers,
        video,
        seen,
        audio,
        heard,
        _alone: alone,
    }
}

/// Pushes `seconds` of the test pattern into `video` as a camera would,
/// 30 pictures a second; answers when each was pushed.
fn film(video: LocalVideo, seconds: f32) -> JoinHandle<Vec<Instant>> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let (mut y, mut uv) = (Vec::new(), Vec::new());
        let mut pushed = Vec::new();
        for n in 0..(seconds * FPS as f32) as u32 {
            let at = Duration::from_micros(u64::from(n) * 1_000_000 / u64::from(FPS));
            std::thread::sleep((start + at).saturating_duration_since(Instant::now()));
            mock::planes(n, W, H, false, &mut y, &mut uv);
            pushed.push(Instant::now());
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
                time: at,
            });
        }
        pushed
    })
}

/// What a display showed of a track: each picture's number, where it
/// carried one it could read, and when.
#[derive(Default)]
struct Shown {
    pictures: Vec<(u32, Instant)>,
    unreadable: usize,
}

/// Watches `video` for `seconds` as a display would, every 4 ms.
fn watch(video: RemoteVideo, seconds: f32) -> JoinHandle<Shown> {
    std::thread::spawn(move || {
        let end = Instant::now() + Duration::from_secs_f32(seconds);
        let mut shown = Shown::default();
        while Instant::now() < end {
            video.frame(|frame| {
                let Pixels::Nv12 {
                    y,
                    y_stride,
                    uv,
                    uv_stride,
                    ..
                } = frame.pixels
                else {
                    panic!("decoded pictures come as planes");
                };
                let picture = Nv12 {
                    width: frame.width,
                    height: frame.height,
                    y,
                    y_stride,
                    uv,
                    uv_stride,
                    matrix: YuvMatrix::Bt709,
                    full_range: false,
                    left_chroma: true,
                    wide: false,
                    transfer: Transfer::Sdr,
                };
                match mock::counter(&picture) {
                    Some(n) => shown.pictures.push((n, Instant::now())),
                    None => shown.unreadable += 1,
                }
            });
            std::thread::sleep(Duration::from_millis(4));
        }
        shown
    })
}

/// How long each picture shown took from being pushed, in ms.
fn latencies(pushed: &[Instant], shown: &Shown) -> Vec<f32> {
    shown
        .pictures
        .iter()
        .map(|&(n, at)| at.duration_since(pushed[n as usize]).as_secs_f32() * 1000.0)
        .collect()
}

fn median(mut values: Vec<f32>) -> f32 {
    values.sort_by(f32::total_cmp);
    values[values.len() / 2]
}

/// Whether two calls on this device send each other pictures in `codec`:
/// it decodes it, and encodes it, AV1 and H.265 in hardware; VP8 comes
/// only from browsers.
fn carries(codec: VideoCodec) -> bool {
    use viso_video::{Codec, Engine, support};
    let platform = match codec {
        VideoCodec::Av1 => Codec::Av1,
        VideoCodec::H265 => Codec::Hevc,
        VideoCodec::H264 => return true,
        VideoCodec::Vp8 => return false,
    };
    support(platform).encode == Some(Engine::Hardware) && support(platform).decode.is_some()
}

#[test]
fn each_codec_this_device_has_carries_pictures() {
    for codec in VideoCodec::ALL {
        if !carries(codec) {
            eprintln!("{codec:?}: not both encoded and decoded here; passed over");
            continue;
        }
        let film_ = call_in(
            &[codec],
            [Some(VideoInput::Pictures), None],
            false,
            |_, text| text.to_owned(),
        );
        let filming = film(film_.video[0].clone().unwrap(), 2.0);
        let watching = watch(film_.seen[1].clone().unwrap(), 2.5);
        let pushed = filming.join().unwrap();
        let shown = watching.join().unwrap();
        let numbers: Vec<u32> = shown.pictures.iter().map(|p| p.0).collect();
        eprintln!("{codec:?}: {} of {} shown", numbers.len(), pushed.len());
        assert!(numbers.windows(2).all(|p| p[1] > p[0]), "{numbers:?}");
        assert_eq!(shown.unreadable, 0);
        assert!(numbers.len() * 10 >= pushed.len() * 8, "{numbers:?}");
        let codecs = film_.peers[0].stats().codecs;
        assert!(
            codecs.iter().any(|c| c == codec.media_type()),
            "{codec:?}: {codecs:?}"
        );
        film_.peers[0].close();
    }
}

#[test]
fn pictures_arrive_decoded_and_in_order_both_ways() {
    let film_ = call([Some(VideoInput::Pictures); 2], false, |_, text| {
        text.to_owned()
    });
    let filming = [0, 1].map(|s| film(film_.video[s].clone().unwrap(), 4.0));
    let watching = [0, 1].map(|s| watch(film_.seen[s].clone().unwrap(), 4.5));
    let pushed = filming.map(|f| f.join().unwrap());
    let shown = watching.map(|w| w.join().unwrap());
    for side in 0..2 {
        // What side `side` shows is the other's.
        let (pushed, shown) = (&pushed[1 - side], &shown[side]);
        let numbers: Vec<u32> = shown.pictures.iter().map(|p| p.0).collect();
        assert!(numbers.windows(2).all(|p| p[1] > p[0]), "{numbers:?}");
        assert_eq!(shown.unreadable, 0);
        let first = numbers[0] as usize;
        assert!(first < 15, "the first picture shown was {first}");
        assert!(
            numbers.len() * 10 >= (pushed.len() - first) * 9,
            "{} of {} shown",
            numbers.len(),
            pushed.len() - first
        );
        let latency = latencies(pushed, shown);
        let median = median(latency.clone());
        eprintln!(
            "side {side} showed {} pictures, {median:.0} ms after they were pushed",
            numbers.len()
        );
        assert!(median < 120.0, "{median} ms");
        let sent = film_.video[1 - side].as_ref().unwrap().stats();
        let received = film_.seen[side].as_ref().unwrap().stats();
        eprintln!("sent {sent:?}\nreceived {received:?}");
        assert_eq!((sent.width, sent.height), (W, H));
        assert_eq!(film_.seen[side].as_ref().unwrap().size(), Some((W, H)));
        assert!(sent.bitrate >= 200_000, "{sent:?}");
        assert!((25.0..35.0).contains(&received.frame_rate), "{received:?}");
        assert_eq!(received.keyframes_asked, 0, "{received:?}");
    }
    let stats = film_.peers[0].stats();
    // The best codec both sides handle.
    let best = common::best_codec();
    assert!(stats.codecs.iter().any(|c| c == best), "{best}: {stats:?}");
    film_.peers[0].close();
}

#[cfg(feature = "view")]
#[test]
fn a_remote_track_plays_in_a_video_view_of_its_name() {
    use viso_media::{VideoEvent, VideoPlayer, VideoSource};

    // A view opened before the call waits for the name.
    let mut player = VideoPlayer::open(&VideoSource::Live("rtc-test-far".into())).unwrap();
    player.play();
    let film_ = call([Some(VideoInput::Pictures), None], true, |_, text| {
        text.to_owned()
    });
    // The far side knows each track by the ids this side gave it.
    let (sent, seen) = (
        film_.video[0].as_ref().unwrap(),
        film_.seen[1].as_ref().unwrap(),
    );
    assert_eq!(seen.track_id(), sent.track_id());
    let (said, heard) = (
        film_.audio[0].as_ref().unwrap(),
        film_.heard[1].as_ref().unwrap(),
    );
    assert_eq!(heard.track_id(), said.track_id());
    assert_ne!(heard.track_id(), seen.track_id());
    assert!(!seen.stream_id().is_empty());
    let showing = seen.show_as("rtc-test-far");
    let filming = film(film_.video[0].clone().unwrap(), 2.0);
    let end = Instant::now() + Duration::from_millis(2500);
    let (mut ready, mut numbers) = (None, Vec::new());
    while Instant::now() < end {
        while let Some(event) = player.poll() {
            if let VideoEvent::Ready(info) = event {
                ready = Some((info.width, info.height));
            }
        }
        if let Some(frame) = player.frame() {
            let planes = frame.planes().expect("lent as planes");
            numbers.push(mock::counter(&planes).expect("a readable picture"));
        }
        std::thread::sleep(Duration::from_millis(4));
    }
    let pushed = filming.join().unwrap();
    let came = film_.seen[1].as_ref().unwrap().stats().frames;
    // Told as the size the path lets the pictures come at.
    assert_eq!(ready, film_.seen[1].as_ref().unwrap().size());
    assert!(numbers.windows(2).all(|p| p[1] > p[0]), "{numbers:?}");
    // Most of the pictures come, the sender giving up some where the
    // path seems short of room; nearly all that come are shown.
    assert!(
        came as usize * 2 >= pushed.len(),
        "{came} of {} came",
        pushed.len()
    );
    assert!(
        numbers.len() * 10 >= came as usize * 9,
        "{} of {came} shown",
        numbers.len()
    );
    // Withdrawn, the name shows the last picture still.
    drop(showing);
    assert!(player.poll().is_none());
    film_.peers[0].close();
}

#[cfg(feature = "screen")]
#[test]
fn a_captured_screen_is_sent_at_its_size() {
    use viso_screen_capture::{CaptureOptions, mock};

    let film_ = call([Some(VideoInput::Screen), None], false, |_, text| {
        text.to_owned()
    });
    let options = CaptureOptions {
        frame_rate: 15,
        ..CaptureOptions::default()
    };
    let track = film_.video[0].as_ref().unwrap();
    let capture = track
        .send_screen(&mock::source(1280, 720), options)
        .unwrap();
    let remote = film_.seen[1].clone().unwrap();
    let end = Instant::now() + Duration::from_secs(2);
    let mut shown = 0;
    while Instant::now() < end {
        shown += usize::from(remote.frame(|_| {}));
        std::thread::sleep(Duration::from_millis(4));
    }
    drop(capture);
    let received = remote.stats();
    assert_eq!(remote.size(), Some((1280, 720)), "{received:?}");
    // The first estimate carries 10 pictures a second of a screen.
    assert!(shown >= 10, "{shown} shown, {received:?}");
    film_.peers[0].close();
}

/// A path between the two sides that, from the first to the second, can
/// lose every picture for a while, and their retransmissions, holds
/// the sound back, and carries at most `limit` bytes a second
/// where set, queueing the rest up to [`QUEUE`]: each side is told the
/// other is at the proxy's face for it.
struct Proxy {
    faces: [SocketAddr; 2],
    real: Arc<Mutex<[Option<SocketAddr>; 2]>>,
    blackout: Arc<AtomicBool>,
    /// Whether retransmissions are lost too, for a loss nothing repairs.
    lose_repairs: Arc<AtomicBool>,
    limit: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

/// The longest a narrow link queues what it carries before it drops it.
const QUEUE: Duration = Duration::from_millis(300);

/// The payload types the call's retransmissions of pictures go at, and its
/// sound at.
const RETRANSMISSIONS: [u8; 9] = [121, 107, 109, 120, 119, 36, 115, 103, 46];
const OPUS: u8 = 111;

impl Proxy {
    fn start(sound_delay: Duration) -> Proxy {
        let sockets = [
            UdpSocket::bind("127.0.0.1:0").unwrap(),
            UdpSocket::bind("127.0.0.1:0").unwrap(),
        ];
        let faces = [
            sockets[0].local_addr().unwrap(),
            sockets[1].local_addr().unwrap(),
        ];
        for socket in &sockets {
            socket.set_nonblocking(true).unwrap();
        }
        let real: Arc<Mutex<[Option<SocketAddr>; 2]>> = Arc::default();
        let blackout = Arc::new(AtomicBool::new(false));
        let lose_repairs = Arc::new(AtomicBool::new(false));
        let limit = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (to, dark, unrepaired, narrow, stopping) = (
            real.clone(),
            blackout.clone(),
            lose_repairs.clone(),
            limit.clone(),
            stop.clone(),
        );
        std::thread::spawn(move || {
            // When the narrow link is free again.
            let mut free = Instant::now();
            let mut queue = BinaryHeap::new();
            let mut order = 0u64;
            let mut buf = [0u8; 2048];
            while !stopping.load(Ordering::Relaxed) {
                let mut idle = true;
                for (face, socket) in sockets.iter().enumerate() {
                    while let Ok((len, _)) = socket.recv_from(&mut buf) {
                        idle = false;
                        let Some(dst) = to.lock().unwrap()[face] else {
                            continue;
                        };
                        let now = Instant::now();
                        let mut due = now;
                        // What comes to the first side's face is the
                        // second's way: the first sends to it.
                        let rtp = len > 12 && (128..192).contains(&buf[0]);
                        let pt = buf[1] & 0x7f;
                        let rtcp = (192..224).contains(&buf[1]);
                        if face == 1 && rtp && !rtcp {
                            if RETRANSMISSIONS.contains(&pt) && unrepaired.load(Ordering::Relaxed) {
                                continue;
                            }
                            if pt == OPUS {
                                due += sound_delay;
                            } else if dark.load(Ordering::Relaxed) {
                                continue;
                            }
                        }
                        let rate = narrow.load(Ordering::Relaxed);
                        if face == 1 && rate > 0 {
                            let gone =
                                free.max(now) + Duration::from_secs_f64(len as f64 / rate as f64);
                            if gone - now > QUEUE {
                                continue;
                            }
                            free = gone;
                            due = due.max(gone);
                        }
                        order += 1;
                        queue.push(Reverse((due, order, 1 - face, dst, buf[..len].to_vec())));
                    }
                }
                let now = Instant::now();
                while queue.peek().is_some_and(|Reverse(p)| p.0 <= now) {
                    let Reverse((_, _, out, dst, bytes)) = queue.pop().unwrap();
                    let _ = sockets[out].send_to(&bytes, dst);
                }
                if idle {
                    std::thread::sleep(Duration::from_micros(200));
                }
            }
        });
        Proxy {
            faces,
            real,
            blackout,
            lose_repairs,
            limit,
            stop,
        }
    }

    /// What side `side` tells the other, its own address in it changed
    /// for its face.
    fn rewrite(&self, side: usize, text: &str) -> String {
        let mut real = self.real.lock().unwrap();
        let mut out = String::with_capacity(text.len());
        for line in text.split_inclusive('\n') {
            let words: Vec<&str> = line.split_whitespace().collect();
            let Some(typ) = words.iter().position(|w| *w == "typ") else {
                out.push_str(line);
                continue;
            };
            let (ip, port) = (words[typ - 2], words[typ - 1]);
            let addr: SocketAddr = format!("{ip}:{port}").parse().unwrap();
            // An address the other side saw it at is a face of the
            // proxy's: it goes on as it is.
            if self.faces.contains(&addr) {
                out.push_str(line);
                continue;
            }
            real[side] = Some(addr);
            let face = self.faces[side];
            out.push_str(&line.replacen(
                &format!(" {ip} {port} typ"),
                &format!(" {} {} typ", face.ip(), face.port()),
                1,
            ));
        }
        out
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

#[test]
fn a_loss_is_repaired_by_a_keyframe_the_receiver_asks_for() {
    let proxy = Arc::new(Proxy::start(Duration::ZERO));
    let rewriting = proxy.clone();
    let film_ = call(
        [Some(VideoInput::Pictures), None],
        false,
        move |side, text| rewriting.rewrite(side, text),
    );
    proxy.lose_repairs.store(true, Ordering::Relaxed);
    let filming = film(film_.video[0].clone().unwrap(), 5.0);
    let watching = watch(film_.seen[1].clone().unwrap(), 5.5);
    std::thread::sleep(Duration::from_millis(2000));
    let dark = Instant::now();
    proxy.blackout.store(true, Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(300));
    proxy.blackout.store(false, Ordering::Relaxed);
    let light = Instant::now();
    let pushed = filming.join().unwrap();
    let shown = watching.join().unwrap();
    let numbers: Vec<u32> = shown.pictures.iter().map(|p| p.0).collect();
    // Nothing broken is shown: every picture reads, in order.
    assert_eq!(shown.unreadable, 0);
    assert!(numbers.windows(2).all(|p| p[1] > p[0]), "{numbers:?}");
    let after = shown
        .pictures
        .iter()
        .find(|(n, _)| pushed[*n as usize] > light)
        .expect("pictures after the loss");
    let recovered = after.1.duration_since(light);
    let lost = numbers
        .windows(2)
        .map(|p| p[1] - p[0] - 1)
        .max()
        .unwrap_or(0);
    let sent = film_.video[0].as_ref().unwrap().stats();
    let received = film_.seen[1].as_ref().unwrap().stats();
    eprintln!(
        "{lost} pictures lost at most in a row; shown again {recovered:?} after the loss; \
         sent {sent:?}; received {received:?}"
    );
    assert!(lost >= 5, "the loss left out {lost}");
    assert!(recovered < Duration::from_millis(800), "{recovered:?}");
    assert!(received.keyframes_asked >= 1, "{received:?}");
    assert!(sent.keyframes_asked >= 1, "{sent:?}");
    assert!(dark < light);
    film_.peers[0].close();
}

#[test]
fn pictures_are_shown_in_step_with_the_sound() {
    // The sound comes 150 ms after the pictures taken with it.
    let delay = Duration::from_millis(150);
    let proxy = Arc::new(Proxy::start(delay));
    let rewriting = proxy.clone();
    let film_ = call(
        [Some(VideoInput::Pictures), None],
        true,
        move |side, text| rewriting.rewrite(side, text),
    );
    // A beep each second, as the picture of that second is taken.
    const BEEPS: [u32; 3] = [2, 3, 4];
    let audio = film_.audio[0].clone().unwrap();
    let start = Instant::now();
    let speaking = std::thread::spawn(move || {
        let mut block = vec![0.0f32; BLOCK];
        for k in 0..500 {
            for (i, x) in block.iter_mut().enumerate() {
                let n = k * BLOCK + i;
                let t = n as f32 / RATE as f32;
                let beep = BEEPS.iter().any(|&s| t >= s as f32 && t < s as f32 + 0.2);
                *x = if beep {
                    0.6 * (TAU * 1000.0 * t).sin()
                } else {
                    0.02 * (TAU * 300.0 * t).sin()
                };
            }
            let due = start + Duration::from_millis(10 * (k as u64 + 1));
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            audio.push(&block, RATE as u32);
        }
    });
    let filming = film(film_.video[0].clone().unwrap(), 5.0);
    let watching = watch(film_.seen[1].clone().unwrap(), 5.5);
    let remote = film_.heard[1].clone().unwrap();
    let listening = std::thread::spawn(move || {
        let begin = Instant::now();
        let mut heard = vec![0.0f32; 560 * BLOCK];
        for (k, block) in heard.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            let due = begin + Duration::from_millis(10 * k as u64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            remote.read(block);
        }
        (begin, heard)
    });
    speaking.join().unwrap();
    filming.join().unwrap();
    let shown = watching.join().unwrap();
    let (begin, heard) = listening.join().unwrap();
    let mut from = 0;
    for second in BEEPS {
        let n = from
            + heard[from..]
                .iter()
                .position(|x| x.abs() > 0.4)
                .expect("a beep was heard");
        from = n + RATE / 2;
        let beep = begin + Duration::from_secs_f64(n as f64 / RATE as f64);
        let (k, at) = *shown
            .pictures
            .iter()
            .find(|(k, _)| *k >= second * FPS)
            .expect("the picture was shown");
        // A picture the sender gave up is never shown: the next one stands
        // in, brought back by the pictures between.
        let picture = at - Duration::from_secs_f64(f64::from(k - second * FPS) / f64::from(FPS));
        let apart = picture.duration_since(beep).as_secs_f32() * 1000.0
            - beep.duration_since(picture).as_secs_f32() * 1000.0;
        eprintln!("second {second}: the picture shown {apart:+.0} ms from the beep");
        assert!(apart.abs() < 60.0, "{apart} ms");
    }
    film_.peers[0].close();
}

/// Pushes `seconds` of BGRA pictures `width × height` into `video` as a
/// screen's capture would, `rate` a second: some pictures of the pattern
/// over and over.
fn share(video: LocalVideo, width: u32, height: u32, rate: u32, seconds: f32) -> JoinHandle<()> {
    std::thread::spawn(move || {
        let pictures: Vec<Vec<u8>> = (0..8)
            .map(|n| {
                let mut rgba = Vec::new();
                mock::rgba(n * 4, width, height, &mut rgba);
                for px in rgba.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
                rgba
            })
            .collect();
        let start = Instant::now();
        for n in 0..(seconds * rate as f32) as u32 {
            let at = Duration::from_micros(u64::from(n) * 1_000_000 / u64::from(rate));
            std::thread::sleep((start + at).saturating_duration_since(Instant::now()));
            video.push(VideoFrame {
                width,
                height,
                pixels: Pixels::Bgra {
                    data: &pictures[n as usize % pictures.len()],
                    stride: width as usize * 4,
                },
                time: at,
            });
        }
    })
}

/// What a track sent, each half second, until `seconds` pass.
fn sample(video: LocalVideo, seconds: f32) -> JoinHandle<Vec<(f32, VideoStats)>> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let mut samples = Vec::new();
        while start.elapsed().as_secs_f32() < seconds {
            std::thread::sleep(Duration::from_millis(500));
            samples.push((start.elapsed().as_secs_f32(), video.stats()));
        }
        samples
    })
}

#[test]
fn a_camera_gives_up_resolution_to_a_narrow_link_and_takes_it_back() {
    let proxy = Arc::new(Proxy::start(Duration::ZERO));
    let rewriting = proxy.clone();
    // H.264, which codes the few pictures here at about the bitrate it is
    // given: the better codecs spend so much less on them that the path is
    // not filled.
    let film_ = call_in(
        &[VideoCodec::H264],
        [Some(VideoInput::Pictures), None],
        false,
        move |side, text| rewriting.rewrite(side, text),
    );
    let video = film_.video[0].clone().unwrap();
    // A camera's 720p, the same few pictures over and over.
    let filming = std::thread::spawn({
        let video = video.clone();
        move || {
            let (mut y, mut uv) = (Vec::new(), Vec::new());
            let pictures: Vec<(Vec<u8>, Vec<u8>)> = (0..8)
                .map(|n| {
                    mock::planes(n * 4, 1280, 720, false, &mut y, &mut uv);
                    (y.clone(), uv.clone())
                })
                .collect();
            let start = Instant::now();
            for n in 0..30 * 30u32 {
                let at = Duration::from_micros(u64::from(n) * 1_000_000 / 30);
                std::thread::sleep((start + at).saturating_duration_since(Instant::now()));
                let (y, uv) = &pictures[n as usize % pictures.len()];
                video.push(VideoFrame {
                    width: 1280,
                    height: 720,
                    pixels: Pixels::Nv12 {
                        y,
                        y_stride: 1280,
                        uv,
                        uv_stride: 1280,
                        matrix: Matrix::Bt709,
                        full_range: false,
                    },
                    time: at,
                });
            }
        }
    });
    let watching = watch(film_.seen[1].clone().unwrap(), 30.0);
    let sampling = sample(video, 30.0);
    // A clear path first, then one of 400 kbit/s, then a clear one again.
    std::thread::sleep(Duration::from_secs(12));
    proxy.limit.store(50_000, Ordering::Relaxed);
    std::thread::sleep(Duration::from_secs(6));
    proxy.limit.store(0, Ordering::Relaxed);
    filming.join().unwrap();
    let samples = sampling.join().unwrap();
    let _ = watching.join().unwrap();
    for (at, stats) in &samples {
        eprintln!(
            "{at:5.1} s: {}x{} at {:.0} fps, {} kbit/s",
            stats.width,
            stats.height,
            stats.frame_rate,
            stats.bitrate / 1000
        );
    }
    let at = |from: f32, to: f32| samples.iter().filter(move |(t, _)| (from..to).contains(t));
    // Up to 540p or more on the clear path.
    assert!(at(8.0, 12.0).any(|(_, s)| s.height >= 540));
    // Down to 360p or less on the narrow one, its frame rate kept.
    assert!(at(15.0, 18.0).all(|(_, s)| s.height <= 360 && s.bitrate <= 400_000));
    assert!(at(15.0, 18.0).all(|(_, s)| s.frame_rate > 20.0));
    // And back up once it clears.
    assert!(at(24.0, 30.0).any(|(_, s)| s.height >= 540));
    film_.peers[0].close();
}

#[test]
fn stopped_tracks_leave_the_call() {
    let film_ = call([Some(VideoInput::Pictures), None], true, |_, text| {
        text.to_owned()
    });
    let camera = film_.video[0].clone().unwrap();
    let filming = film(camera.clone(), 2.0);
    std::thread::sleep(Duration::from_secs(1));
    camera.stop();
    // The next offer says this side sends nothing on the section.
    loop {
        let (side, event) = next(&film_.peers, [false; 2]);
        if let (0, Some(Event::NegotiationNeeded)) = (side, event) {
            break;
        }
    }
    let offer = wait(film_.peers[0].create_offer()).unwrap();
    let video = &offer[offer.find("m=video").unwrap()..];
    assert!(
        video.contains("a=recvonly") || video.contains("a=inactive"),
        "{offer}"
    );
    let answer = wait(film_.peers[1].accept_offer(&offer)).unwrap();
    wait(film_.peers[0].accept_answer(&answer)).unwrap();
    filming.join().unwrap();
    let seen = film_.seen[1].as_ref().unwrap();
    // The other side's track ends with it.
    assert!(seen.is_ended());
    let stopped = seen.stats().frames;
    assert!(stopped > 10, "{stopped} pictures before the stop");
    std::thread::sleep(Duration::from_millis(500));
    // No picture since, a track added later going on a section of its own.
    assert!(seen.stats().frames <= stopped + 1);
    assert!(camera.stats().frames <= stopped + 2);
    let again = film_.peers[0].add_video(VideoInput::Pictures).unwrap();
    assert_ne!(again.track_id(), camera.track_id());
    // A track of sound stops the same way.
    let said = film_.audio[0].clone().unwrap();
    said.stop();
    loop {
        let (side, event) = next(&film_.peers, [false; 2]);
        if let (0, Some(Event::NegotiationNeeded)) = (side, event) {
            break;
        }
    }
    let offer = wait(film_.peers[0].create_offer()).unwrap();
    let audio = &offer[offer.find("m=audio").unwrap()..offer.find("m=video").unwrap()];
    assert!(!audio.contains("a=sendrecv"), "{offer}");
    assert!(offer.matches("m=video").count() == 2, "{offer}");
    let heard = film_.heard[1].as_ref().unwrap();
    assert!(!heard.is_ended());
    let answer = wait(film_.peers[1].accept_offer(&offer)).unwrap();
    wait(film_.peers[0].accept_answer(&answer)).unwrap();
    assert!(heard.is_ended());
    film_.peers[0].close();
}

#[test]
fn a_shared_screen_keeps_its_size_and_gives_up_frames() {
    let proxy = Arc::new(Proxy::start(Duration::ZERO));
    let rewriting = proxy.clone();
    let film_ = call(
        [Some(VideoInput::Pictures), None],
        false,
        move |side, text| rewriting.rewrite(side, text),
    );
    // A screen shared once the call is on, its camera sending nothing.
    let screen = film_.peers[0].add_video(VideoInput::Screen).unwrap();
    let offer = wait(film_.peers[0].create_offer()).unwrap();
    let answer = wait(film_.peers[1].accept_offer(&proxy.rewrite(0, &offer))).unwrap();
    wait(film_.peers[0].accept_answer(&proxy.rewrite(1, &answer))).unwrap();
    let seen = loop {
        let (side, event) = next(&film_.peers, [false; 2]);
        if let (1, Some(Event::Video(video))) = (side, event) {
            break video;
        }
    };
    // An odd size, as a window's can be.
    let sharing = share(screen.clone(), 1281, 721, 30, 10.0);
    let sampling = sample(screen.clone(), 10.0);
    std::thread::sleep(Duration::from_secs(5));
    proxy.limit.store(40_000, Ordering::Relaxed);
    sharing.join().unwrap();
    let samples = sampling.join().unwrap();
    for (at, stats) in &samples {
        eprintln!(
            "{at:5.1} s: {}x{} at {:.0} fps, {} kbit/s",
            stats.width,
            stats.height,
            stats.frame_rate,
            stats.bitrate / 1000
        );
    }
    // Its size, less the odd column and row, all along; a screen's rate.
    let sent = samples.iter().filter(|(_, s)| s.frames > 0);
    assert!(
        sent.clone()
            .all(|(_, s)| (s.width, s.height) == (1280, 720))
    );
    let settled = samples.iter().filter(|(t, _)| *t > 3.5);
    assert!(
        settled.clone().all(|(_, s)| s.frame_rate <= 16.0),
        "{samples:?}"
    );
    // Fewer pictures on the narrow path, the rate counted over the second
    // before each sample.
    let late = samples.iter().filter(|(t, _)| *t > 9.0);
    assert!(
        late.clone().all(|(_, s)| s.frame_rate <= 6.0),
        "{samples:?}"
    );
    assert_eq!(seen.size(), Some((1280, 720)));
    film_.peers[0].close();
}
