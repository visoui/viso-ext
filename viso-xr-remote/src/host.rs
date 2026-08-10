//! The desktop's side: a listener a headset connects to, and the session
//! with it — its latest tracking to draw with, and each frame drawn coded
//! and sent back, naming the tracking it was drawn for.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, SyncSender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use viso_video::{Codec, EncoderConfig, ParameterSets, Picture, StreamEncoder, Transfer};

use crate::RemoteError;
use crate::wire::{Frame, Haptic, Hello, Message, Setup, Tracking};

/// How long a headset has to say hello once it connects.
const HELLO_WITHIN: Duration = Duration::from_secs(5);
/// How long a coded frame may take to come out of the encoder.
const CODED_WITHIN: Duration = Duration::from_millis(100);
/// Frames waiting to be written before the next one is skipped rather
/// than coded: the link is slower than the frames.
const BACKLOG: usize = 2;

/// How the desktop codes the stream; the headset's hello fills in the rest.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct HostOptions {
    /// The codec, where the headset decodes it: HEVC where it does, else
    /// H.264, when `None`.
    pub codec: Option<Codec>,
    /// Bits a second; the encoder's own for the size and rate when `None`.
    pub bitrate: Option<u32>,
    /// Code HDR (10-bit HEVC, PQ) where the headset shows it.
    pub hdr: bool,
}

/// A listener for headsets.
#[derive(Debug)]
pub struct RemoteHost {
    listener: TcpListener,
}

impl RemoteHost {
    pub fn bind(addr: impl ToSocketAddrs) -> io::Result<RemoteHost> {
        Ok(RemoteHost {
            listener: TcpListener::bind(addr)?,
        })
    }

    pub fn local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Waits for a headset, takes its hello, and opens the session with
    /// an encoder for the picture it asks for.
    pub fn accept(&self, options: HostOptions) -> Result<HostSession, RemoteError> {
        let (stream, _) = self.listener.accept()?;
        HostSession::open(stream, options)
    }
}

/// What the headset has sent, as the reading thread keeps it.
#[derive(Default)]
struct Inbox {
    tracking: Option<Tracking>,
    keyframe_wanted: bool,
    closed: Option<String>,
}

struct Shared {
    inbox: Mutex<Inbox>,
    /// Told when tracking comes or the link closes.
    changed: Condvar,
    /// Messages queued for the writing thread and not yet written.
    queued: AtomicUsize,
}

/// What became of a frame handed to [`HostSession::send`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sent {
    /// Coded and queued, this many bytes.
    Coded(usize),
    /// Not coded: the link has not taken the frames before it yet.
    Skipped,
}

/// The session with one headset.
pub struct HostSession {
    hello: Hello,
    config: EncoderConfig,
    encoder: StreamEncoder,
    shared: Arc<Shared>,
    out: Option<SyncSender<Vec<u8>>>,
    threads: Vec<JoinHandle<()>>,
    stream: TcpStream,
    /// The sets the headset was last told.
    told: Option<ParameterSets>,
    start: Instant,
    last_pts: Option<Duration>,
    stats: HostStats,
}

/// Counts over a session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostStats {
    pub coded: u64,
    pub skipped: u64,
    pub keyframes: u64,
    pub bytes: u64,
}

impl std::fmt::Debug for HostSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostSession")
            .field("hello", &self.hello)
            .field("config", &self.config)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl HostSession {
    fn open(stream: TcpStream, options: HostOptions) -> Result<HostSession, RemoteError> {
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(HELLO_WITHIN))?;
        let mut body = Vec::new();
        let hello = match Message::read(&mut &stream, &mut body)? {
            Some(Message::Hello(h)) => h,
            _ => {
                return Err(RemoteError::Protocol(
                    "the headset did not say hello".into(),
                ));
            }
        };
        stream.set_read_timeout(None)?;
        let [w, h] = hello.eye_size;
        let codec = match options.codec {
            Some(Codec::Hevc) | None if hello.hevc => Codec::Hevc,
            _ => Codec::H264,
        };
        let hdr = options.hdr && hello.hdr && codec == Codec::Hevc;
        let mut config = EncoderConfig::new(w * 2, h, f64::from(hello.refresh.max(1.0)))
            .codec(codec)
            .realtime(true)
            .transfer(if hdr { Transfer::Pq } else { Transfer::Sdr });
        if let Some(b) = options.bitrate {
            config = config.bitrate(b);
        }
        let encoder = StreamEncoder::new(config)?;
        let shared = Arc::new(Shared {
            inbox: Mutex::new(Inbox::default()),
            changed: Condvar::new(),
            queued: AtomicUsize::new(0),
        });
        let (out, queue) = mpsc::sync_channel::<Vec<u8>>(BACKLOG + 2);
        let reader = {
            let shared = shared.clone();
            let mut stream = stream.try_clone()?;
            std::thread::Builder::new()
                .name("viso-xr-remote read".into())
                .spawn(move || {
                    let mut body = Vec::new();
                    let why = loop {
                        match Message::read(&mut stream, &mut body) {
                            Ok(Some(Message::Tracking(t))) => {
                                let mut inbox =
                                    shared.inbox.lock().unwrap_or_else(|e| e.into_inner());
                                inbox.tracking = Some(*t);
                                drop(inbox);
                                shared.changed.notify_all();
                            }
                            Ok(Some(Message::KeyframeWanted)) => {
                                shared
                                    .inbox
                                    .lock()
                                    .unwrap_or_else(|e| e.into_inner())
                                    .keyframe_wanted = true;
                            }
                            Ok(Some(_)) => {}
                            Ok(None) => break "the headset left".to_owned(),
                            Err(e) => break e.to_string(),
                        }
                    };
                    shared
                        .inbox
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .closed
                        .get_or_insert(why);
                    shared.changed.notify_all();
                })?
        };
        let writer = {
            let shared = shared.clone();
            let mut stream = stream.try_clone()?;
            std::thread::Builder::new()
                .name("viso-xr-remote write".into())
                .spawn(move || {
                    use std::io::Write;
                    for bytes in queue {
                        let wrote = stream.write_all(&bytes);
                        shared.queued.fetch_sub(1, Ordering::AcqRel);
                        if let Err(e) = wrote {
                            shared
                                .inbox
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .closed
                                .get_or_insert(e.to_string());
                            shared.changed.notify_all();
                            break;
                        }
                    }
                })?
        };
        Ok(HostSession {
            hello,
            config,
            encoder,
            shared,
            out: Some(out),
            threads: vec![reader, writer],
            stream,
            told: None,
            start: Instant::now(),
            last_pts: None,
            stats: HostStats::default(),
        })
    }

    /// What the headset asked for.
    pub fn hello(&self) -> &Hello {
        &self.hello
    }

    /// How the frames are coded: both eyes side by side, the left first.
    pub fn config(&self) -> &EncoderConfig {
        &self.config
    }

    pub fn stats(&self) -> HostStats {
        self.stats
    }

    /// Why the link closed, once it has.
    pub fn closed(&self) -> Option<String> {
        self.inbox().closed.clone()
    }

    fn inbox(&self) -> std::sync::MutexGuard<'_, Inbox> {
        self.shared.inbox.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The headset's latest tracking, if it has sent any.
    pub fn tracking(&self) -> Option<Tracking> {
        self.inbox().tracking
    }

    /// Tracking newer than `after` (any, for `None`), waiting up to
    /// `timeout` for it; an error once the link has closed.
    pub fn wait_tracking(
        &self,
        after: Option<u32>,
        timeout: Duration,
    ) -> Result<Option<Tracking>, RemoteError> {
        let deadline = Instant::now() + timeout;
        let mut inbox = self.inbox();
        loop {
            if let Some(t) = inbox.tracking
                && after.is_none_or(|seq| t.seq != seq)
            {
                return Ok(Some(t));
            }
            if let Some(why) = &inbox.closed {
                return Err(RemoteError::Closed(why.clone()));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            inbox = self
                .shared
                .changed
                .wait_timeout(inbox, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    /// Codes `picture` — both eyes side by side, as [`config`](Self::config)
    /// sizes it — drawn for `tracking`, and sends it. Where the link has not
    /// taken the frames before it, the picture is skipped instead, so the
    /// headset is never shown one late.
    pub fn send(&mut self, picture: Picture<'_>, tracking: &Tracking) -> Result<Sent, RemoteError> {
        let (key, closed) = {
            let mut inbox = self.inbox();
            (
                std::mem::take(&mut inbox.keyframe_wanted),
                inbox.closed.clone(),
            )
        };
        if let Some(why) = closed {
            return Err(RemoteError::Closed(why));
        }
        if self.shared.queued.load(Ordering::Acquire) >= BACKLOG && !key {
            self.stats.skipped += 1;
            return Ok(Sent::Skipped);
        }
        // Each picture strictly after the last, on the session's clock.
        let mut pts = self.start.elapsed();
        if let Some(last) = self.last_pts
            && pts <= last
        {
            pts = last + Duration::from_micros(1);
        }
        self.last_pts = Some(pts);
        if key {
            self.encoder.push_keyframe(picture, pts)?;
        } else {
            self.encoder.push(picture, pts)?;
        }
        let mut bytes = 0;
        // A realtime encoder hands each picture straight out.
        let mut wait = CODED_WITHIN;
        while let Some(p) = self.encoder.wait_packet(wait)? {
            wait = Duration::ZERO;
            if let Some(sets) = self.encoder.parameter_sets()
                && self.told.as_ref() != Some(&sets)
            {
                let setup = Message::Setup(Setup {
                    codec: self.config.codec,
                    width: self.config.width,
                    height: self.config.height,
                    transfer: self.config.transfer,
                    sets: sets.clone(),
                });
                self.queue(setup.encode())?;
                self.told = Some(sets);
            }
            if p.keyframe {
                self.stats.keyframes += 1;
            }
            let message = Message::Frame(Frame {
                seq: tracking.seq,
                time: tracking.time,
                views: tracking.views,
                pts_ns: p.pts.as_nanos() as u64,
                keyframe: p.keyframe,
                data: p.data,
            })
            .encode();
            bytes += message.len();
            self.queue(message)?;
        }
        self.stats.coded += 1;
        self.stats.bytes += bytes as u64;
        Ok(Sent::Coded(bytes))
    }

    /// Pulses a controller.
    pub fn vibrate(&mut self, haptic: Haptic) -> Result<(), RemoteError> {
        self.queue(Message::Haptic(haptic).encode())
    }

    fn queue(&mut self, bytes: Vec<u8>) -> Result<(), RemoteError> {
        let out = self.out.as_ref().expect("open until dropped");
        self.shared.queued.fetch_add(1, Ordering::AcqRel);
        out.send(bytes).map_err(|_| {
            self.shared.queued.fetch_sub(1, Ordering::AcqRel);
            RemoteError::Closed(
                self.closed()
                    .unwrap_or_else(|| "the link is closed".to_owned()),
            )
        })
    }
}

impl Drop for HostSession {
    fn drop(&mut self) {
        // The writer ends with its queue, the reader with the socket.
        self.out = None;
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
