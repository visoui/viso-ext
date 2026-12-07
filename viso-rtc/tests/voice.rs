//! Calls carrying voice between two sides in one process: heard soon
//! after it is spoken, and heard whole over a path that loses and
//! delays.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::f32::consts::TAU;
use std::net::{SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::{Call, Voice, wait};
use viso_rtc::{AudioSource, CandidateKind, LocalAudio, Quality, RemoteAudio};

const RATE: usize = 48_000;
/// What is pushed and read at a time: 10 ms.
const BLOCK: usize = RATE / 100;

/// Pushes `seconds` of `signal` into `audio` as a microphone would, a
/// block each 10 ms once it was captured; answers when its first sample
/// was.
fn speak(
    audio: LocalAudio,
    seconds: f32,
    signal: impl Fn(usize) -> f32 + Send + 'static,
) -> JoinHandle<Instant> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let blocks = (seconds * 100.0) as usize;
        let mut block = vec![0.0f32; BLOCK];
        for k in 0..blocks {
            for (i, x) in block.iter_mut().enumerate() {
                *x = signal(k * BLOCK + i);
            }
            let due = start + Duration::from_millis(10 * (k as u64 + 1));
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            audio.push(&block, RATE as u32);
        }
        start
    })
}

/// Reads `seconds` of `audio` as a device would, a block each 10 ms;
/// answers when its first sample played, and what played.
fn listen(audio: RemoteAudio, seconds: f32) -> JoinHandle<(Instant, Vec<f32>)> {
    std::thread::spawn(move || {
        let start = Instant::now();
        let blocks = (seconds * 100.0) as usize;
        let mut heard = vec![0.0f32; blocks * BLOCK];
        for (k, block) in heard.as_chunks_mut::<BLOCK>().0.iter_mut().enumerate() {
            let due = start + Duration::from_millis(10 * k as u64);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            audio.read(block);
        }
        (start, heard)
    })
}

fn tone(freq: f32, amplitude: f32, n: usize) -> f32 {
    amplitude * (TAU * freq * n as f32 / RATE as f32).sin()
}

/// The share of `x`'s energy at `freq`.
fn share_at(x: &[f32], freq: f32) -> f32 {
    let coeff = 2.0 * (TAU * freq / RATE as f32).cos();
    let (mut s1, mut s2) = (0.0f64, 0.0f64);
    for &v in x {
        let s = f64::from(v) + f64::from(coeff) * s1 - s2;
        s2 = s1;
        s1 = s;
    }
    let power = s1 * s1 + s2 * s2 - f64::from(coeff) * s1 * s2;
    let energy: f64 = x.iter().map(|v| f64::from(*v).powi(2)).sum();
    (2.0 * power / (x.len() as f64 * energy)) as f32
}

/// How long, in ms, each burst a side spoke at `bursts` seconds took to
/// be heard: its first loud sample's way from one clock to the other.
fn delays(spoke: Instant, heard: (Instant, Vec<f32>), bursts: &[f32]) -> Vec<f32> {
    let (start, samples) = heard;
    let mut from = 0;
    bursts
        .iter()
        .map(|&at| {
            let spoken = spoke + Duration::from_secs_f32(at);
            let after = spoken.saturating_duration_since(start).as_secs_f32();
            let first = from.max((after * RATE as f32) as usize);
            let n = first
                + samples[first..]
                    .iter()
                    .position(|x| x.abs() > 0.45)
                    .expect("a burst was heard");
            from = n + RATE / 2;
            let played = start + Duration::from_secs_f32(n as f32 / RATE as f32);
            played.duration_since(spoken).as_secs_f32() * 1000.0
        })
        .collect()
}

/// A voice-like hum, and on it louder bursts at `bursts` seconds, each
/// 300 ms, at `freq`.
/// A voice-like sound: a 180 Hz voice's harmonics, rising and falling
/// as syllables do.
fn voice_like(n: usize) -> f32 {
    let t = n as f32 / RATE as f32;
    let syllables = 0.5 + 0.5 * (TAU * 3.0 * t).sin();
    let harmonics: f32 = (1..=5)
        .map(|k| tone(180.0 * k as f32, 1.0, n) / k as f32)
        .sum();
    0.2 * syllables * harmonics
}

/// The share of `x`'s energy at `freq`, over its loud 20 ms pieces.
fn voiced_share_at(x: &[f32], freq: f32) -> f32 {
    let shares: Vec<f32> = x
        .as_chunks::<{ RATE / 50 }>()
        .0
        .iter()
        .filter(|piece| piece.iter().map(|v| v * v).sum::<f32>() / piece.len() as f32 > 1e-3)
        .map(|piece| share_at(piece, freq))
        .collect();
    shares.iter().sum::<f32>() / shares.len() as f32
}

fn hum_with_bursts(freq: f32, bursts: &'static [f32]) -> impl Fn(usize) -> f32 + Send {
    move |n| {
        let t = n as f32 / RATE as f32;
        let burst = bursts.iter().any(|&at| t >= at && t < at + 0.3);
        tone(300.0, 0.1, n) + if burst { tone(freq, 0.6, n) } else { 0.0 }
    }
}

#[test]
fn each_side_is_heard_soon_after_it_speaks() {
    let voice = Voice::samples(|_, text| text.to_owned());
    const A: &[f32] = &[1.0, 2.0, 3.0];
    const B: &[f32] = &[1.5, 2.5, 3.5];
    let speaking = [
        speak(voice.local[0].clone(), 4.0, hum_with_bursts(1000.0, A)),
        speak(voice.local[1].clone(), 4.0, hum_with_bursts(700.0, B)),
    ];
    let listening = [
        listen(voice.remote[0].clone(), 4.0),
        listen(voice.remote[1].clone(), 4.0),
    ];
    let [a, b] = speaking.map(|s| s.join().unwrap());
    let [heard_by_a, heard_by_b] = listening.map(|l| l.join().unwrap());
    assert!(share_at(&heard_by_b.1[RATE * 2..RATE * 2 + RATE / 4], 1000.0) > 0.5);
    assert!(share_at(&heard_by_a.1[RATE * 5 / 2..RATE * 5 / 2 + RATE / 4], 700.0) > 0.5);
    let a_to_b = delays(a, heard_by_b, A);
    let b_to_a = delays(b, heard_by_a, B);
    eprintln!("mouth to ear: a to b {a_to_b:?} ms, b to a {b_to_a:?} ms");
    for delay in a_to_b.iter().chain(&b_to_a) {
        assert!((10.0..150.0).contains(delay), "{delay} ms");
    }
    for remote in &voice.remote {
        let stats = remote.stats();
        assert!(stats.decoded > 190, "{stats:?}");
        assert!(stats.concealed <= 2, "{stats:?}");
    }
    voice.peers[0].close();
}

#[test]
fn a_muted_side_sends_next_to_nothing() {
    let voice = Voice::samples(|_, text| text.to_owned());
    voice.local[0].set_muted(true);
    assert!(voice.local[0].is_muted());
    let speaking = speak(voice.local[0].clone(), 2.0, |n| tone(440.0, 0.5, n));
    let listening = listen(voice.remote[1].clone(), 2.0);
    speaking.join().unwrap();
    let (_, heard) = listening.join().unwrap();
    let loudest = heard.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    assert!(loudest < 0.01, "{loudest}");
    assert_eq!(voice.local[0].level(), 0.0);
    // The other side plays it softer, or not at all, for itself alone.
    voice.local[0].set_muted(false);
    voice.remote[1].set_volume(0.5);
    let speaking = speak(voice.local[0].clone(), 1.5, |n| tone(440.0, 0.5, n));
    let listening = listen(voice.remote[1].clone(), 1.5);
    speaking.join().unwrap();
    let (_, heard) = listening.join().unwrap();
    let loudest = heard.iter().fold(0.0f32, |m, x| m.max(x.abs()));
    assert!((0.15..0.4).contains(&loudest), "{loudest}");
}

/// A path between the two sides that loses a share of what it carries
/// and delays the rest each by up to some time, once impaired, and
/// carries from the first side to the second at most `limit` bytes a
/// second where set, queueing the rest up to [`QUEUE`]: each side is told
/// the other is at the proxy's face for it.
struct Proxy {
    /// The addresses standing for each side, toward the other.
    faces: [SocketAddr; 2],
    /// Each side's own address.
    real: Arc<Mutex<[Option<SocketAddr>; 2]>>,
    impaired: Arc<AtomicBool>,
    limit: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
}

/// The longest a narrow link queues what it carries before it drops it.
const QUEUE: Duration = Duration::from_millis(300);

impl Proxy {
    fn start(loss: f32, jitter: Duration) -> Proxy {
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
        let impaired = Arc::new(AtomicBool::new(false));
        let limit = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (to, on, narrow, stopping) =
            (real.clone(), impaired.clone(), limit.clone(), stop.clone());
        std::thread::spawn(move || {
            let mut seed = 0x9e37_79b9_7f4a_7c15u64;
            let mut random = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                (seed >> 11) as f64 / (1u64 << 53) as f64
            };
            let mut queue = BinaryHeap::new();
            let mut order = 0u64;
            let mut buf = [0u8; 2048];
            // When the narrow link is free again.
            let mut free = Instant::now();
            while !stopping.load(Ordering::Relaxed) {
                let mut idle = true;
                for (face, socket) in sockets.iter().enumerate() {
                    while let Ok((len, _)) = socket.recv_from(&mut buf) {
                        idle = false;
                        // What came to one side's face goes to that side,
                        // from the other's.
                        let Some(dst) = to.lock().unwrap()[face] else {
                            continue;
                        };
                        let now = Instant::now();
                        let mut due = if on.load(Ordering::Relaxed) {
                            if random() < f64::from(loss) {
                                continue;
                            }
                            now + jitter.mul_f64(random())
                        } else {
                            now
                        };
                        // The first side's face is what the second sends
                        // to: what comes to the second's is the first's.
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
            impaired,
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
fn a_voice_is_heard_whole_over_a_lossy_jittery_path() {
    let proxy = Arc::new(Proxy::start(0.1, Duration::from_millis(50)));
    let rewriting = proxy.clone();
    let voice = Voice::samples(move |side, text| rewriting.rewrite(side, text));
    proxy.impaired.store(true, Ordering::Relaxed);
    let seconds = 12.0;
    let speaking = speak(voice.local[0].clone(), seconds, voice_like);
    let listening = listen(voice.remote[1].clone(), seconds);
    speaking.join().unwrap();
    let (_, heard) = listening.join().unwrap();
    let stats = voice.remote[1].stats();
    eprintln!("{stats:?}");

    // Once started, it plays on: no silence longer than 60 ms.
    let span = &heard[RATE * 2..RATE * 11];
    let mut longest = 0;
    let mut run = 0;
    for x in span {
        run = if x.abs() < 1e-3 { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let longest_ms = longest as f32 * 1000.0 / RATE as f32;
    assert!(longest_ms <= 60.0, "{longest_ms} ms of silence");
    let share = voiced_share_at(span, 180.0);
    assert!(share > 0.4, "{share}");

    // About a tenth lost, the most of it found again by the packet after,
    // once the sender heard of the loss; the delay aimed at settled above
    // the path's jitter, not far above it.
    let frames = (stats.decoded + stats.concealed + stats.recovered) as f32;
    let lost = (stats.concealed + stats.recovered) as f32 / frames;
    assert!((0.04..0.2).contains(&lost), "{stats:?}");
    assert!(stats.recovered > 0, "{stats:?}");
    assert!((40.0..=150.0).contains(&stats.target_delay), "{stats:?}");

    // The side hearing it sees the loss, and told its quality fell.
    let heard = voice.peers[1].stats();
    assert!(
        heard
            .received_loss
            .is_some_and(|loss| (0.03..0.25).contains(&loss)),
        "{heard:?}"
    );
    assert_ne!(heard.quality, Quality::Good, "{heard:?}");
    let mut told = Vec::new();
    while let Some(Some(event)) =
        common::block_on(voice.peers[1].next_event(), Duration::from_millis(50))
    {
        if let viso_rtc::Event::Quality(quality) = event {
            told.push(quality);
        }
    }
    assert_eq!(told.last(), Some(&heard.quality), "{told:?}");
    voice.peers[0].close();
}

#[test]
fn a_track_added_to_a_call_is_offered_and_heard() {
    viso_rtc::testing::play_on_device(false);
    let (mut call, _chat) = Call::new();
    call.connected();
    // The side that answered adds a track: it asks for an offer of its
    // own.
    let added = call.peers[1].add_audio(AudioSource::Samples).unwrap();
    call.until(|call| call.negotiate[1] > 0);
    let offer = wait(call.peers[1].create_offer()).unwrap();
    assert!(offer.contains("m=audio"), "{offer}");
    let answer = wait(call.peers[0].accept_offer(&offer)).unwrap();
    wait(call.peers[1].accept_answer(&answer)).unwrap();
    call.until(|call| !call.audio[0].is_empty());
    let speaking = speak(added, 1.5, voice_like);
    let listening = listen(call.audio[0][0].clone(), 1.5);
    speaking.join().unwrap();
    let (_, heard) = listening.join().unwrap();
    let share = voiced_share_at(&heard[RATE / 2..], 180.0);
    assert!(share > 0.4, "{share}");
    // Nothing comes the other way: the answering side sends nothing.
    assert!(call.audio[1].is_empty() || call.audio[1][0].stats().decoded == 0);
}

#[test]
fn stats_tell_the_path_and_what_it_carries() {
    let voice = Voice::samples(|_, text| text.to_owned());
    let speaking = [
        speak(voice.local[0].clone(), 3.0, voice_like),
        speak(voice.local[1].clone(), 3.0, voice_like),
    ];
    let listening = [
        listen(voice.remote[0].clone(), 3.0),
        listen(voice.remote[1].clone(), 3.0),
    ];
    for thread in speaking {
        thread.join().unwrap();
    }
    for thread in listening {
        thread.join().unwrap();
    }
    for peer in &voice.peers {
        let stats = peer.stats();
        eprintln!("{stats:?}");
        let path = stats.path.expect("a path");
        assert_eq!(path.local_kind, CandidateKind::Host);
        assert_eq!(path.remote_kind, CandidateKind::Host);
        assert!(path.local.ip().is_loopback() && !path.tcp && !path.is_relayed());
        assert!(
            stats.rtt.is_some_and(|rtt| rtt < Duration::from_millis(50)),
            "{stats:?}"
        );
        assert_eq!(stats.codecs, ["audio/opus"]);
        assert_eq!(stats.audio_bitrate, 32_000);
        for bitrate in [stats.send_bitrate, stats.receive_bitrate] {
            assert!((25_000..90_000).contains(&bitrate), "{stats:?}");
        }
        assert!(
            stats
                .audio_delay
                .is_some_and(|d| d < Duration::from_millis(100))
        );
        assert!(stats.jitter.is_some());
        assert_eq!(stats.received_loss.unwrap_or(0.0), 0.0);
        assert_eq!(stats.quality, Quality::Good);
    }
    voice.peers[0].close();
}

#[test]
fn the_voice_bitrate_follows_a_narrow_link_and_recovers() {
    let proxy = Arc::new(Proxy::start(0.0, Duration::ZERO));
    let rewriting = proxy.clone();
    let voice = Voice::samples(move |side, text| rewriting.rewrite(side, text));
    let stop = Arc::new(AtomicBool::new(false));
    let speaking = {
        let (audio, stop) = (voice.local[0].clone(), stop.clone());
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut block = vec![0.0f32; BLOCK];
            let mut k = 0;
            while !stop.load(Ordering::Relaxed) {
                for (i, x) in block.iter_mut().enumerate() {
                    *x = voice_like(k * BLOCK + i);
                }
                k += 1;
                let due = start + Duration::from_millis(10 * k as u64);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                audio.push(&block, RATE as u32);
            }
        })
    };
    let sender = &voice.peers[0];
    let until = |what: &str, within: u64, done: &dyn Fn(u32) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(within);
        loop {
            let stats = sender.stats();
            if done(stats.audio_bitrate) {
                eprintln!("{what}: {stats:?}");
                return;
            }
            assert!(Instant::now() < deadline, "{what}: {stats:?}");
            std::thread::sleep(Duration::from_millis(250));
        }
    };
    std::thread::sleep(Duration::from_secs(3));
    assert_eq!(sender.stats().audio_bitrate, 32_000);
    // 36 kbit/s for what carries 45 at full rate.
    proxy.limit.store(4_500, Ordering::Relaxed);
    until("narrowed", 15, &|bitrate| bitrate <= 22_000);
    proxy.limit.store(0, Ordering::Relaxed);
    until("widened", 25, &|bitrate| bitrate >= 30_000);
    stop.store(true, Ordering::Relaxed);
    speaking.join().unwrap();
    voice.peers[0].close();
}
