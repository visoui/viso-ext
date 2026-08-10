//! The headset's side: the link to the desktop, the tracking sent each
//! frame, and the coded frames that come back decoded, the newest handed
//! out with the views it was drawn for.

use std::collections::VecDeque;
use std::io::Write;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use viso_video::{DecodedFrame, Nv12, Packet, StreamDecoder, StreamFormat, VideoError};

use crate::RemoteError;
use crate::wire::{Frame, Haptic, Hello, Message, Setup, Tracking, View};

/// How many sent trackings are remembered, to time the frames drawn for
/// them.
const REMEMBERED: usize = 256;
/// Messages read ahead of the frames polled.
const INBOX: usize = 8;

/// A decoded frame, with what it was drawn for. Valid until the client is
/// polled again.
#[derive(Debug, Clone, Copy)]
pub struct RemoteFrame<'a> {
    /// Both eyes side by side, the left first.
    pub picture: Nv12<'a>,
    /// The tracking it was drawn for.
    pub seq: u32,
    pub time: i64,
    /// Where each eye was as it was drawn: hand them to the compositor with
    /// the picture, so it reprojects to where the eyes are now.
    pub views: [View; 2],
    /// From sending the tracking to this frame decoded.
    pub latency: Option<Duration>,
}

impl RemoteFrame<'_> {
    /// The picture as opaque RGBA rows, for a display that takes no planes.
    pub fn to_rgba(&self, out: &mut Vec<u8>) -> bool {
        DecodedFrame {
            pts: Duration::ZERO,
            picture: self.picture,
        }
        .to_rgba(out)
    }
}

/// Counts over a session.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct ClientStats {
    /// Frames decoded, and those of them shown (the rest came in a burst
    /// and only the newest was handed out).
    pub decoded: u64,
    pub shown: u64,
    pub bytes: u64,
    /// The mean latency of the frames shown, in milliseconds.
    pub mean_latency_ms: f64,
    pub keyframes_asked: u64,
}

/// What a decoded picture was drawn for.
#[derive(Debug, Clone, Copy)]
struct Meta {
    pts_ns: u64,
    seq: u32,
    time: i64,
    views: [View; 2],
}

/// The link to a desktop drawing for this headset.
pub struct RemoteClient {
    stream: TcpStream,
    inbox: Receiver<Result<Message, String>>,
    reader: Option<JoinHandle<()>>,
    setup: Option<Setup>,
    decoder: Option<StreamDecoder>,
    /// Pushed frames not yet decoded, in order.
    pending: VecDeque<Meta>,
    /// Waiting for a keyframe to begin decoding at.
    waiting_key: bool,
    sent: VecDeque<(u32, Instant)>,
    haptics: Vec<Haptic>,
    closed: Option<String>,
    stats: ClientStats,
    latency_sum: f64,
}

impl std::fmt::Debug for RemoteClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteClient")
            .field("setup", &self.setup)
            .field("stats", &self.stats)
            .finish_non_exhaustive()
    }
}

impl RemoteClient {
    /// Connects to the desktop at `addr` and says `hello`.
    pub fn connect(addr: impl ToSocketAddrs, hello: Hello) -> Result<RemoteClient, RemoteError> {
        let mut stream = TcpStream::connect(addr)?;
        stream.set_nodelay(true)?;
        stream.write_all(&Message::Hello(hello).encode())?;
        // Bounded: a headset that takes frames slower than they come holds
        // the link back, and the desktop skips frames, rather than this
        // side queueing them late.
        let (tx, inbox) = mpsc::sync_channel(INBOX);
        let mut read = stream.try_clone()?;
        let reader = std::thread::Builder::new()
            .name("viso-xr-remote read".into())
            .spawn(move || {
                let mut body = Vec::new();
                loop {
                    let m = match Message::read(&mut read, &mut body) {
                        Ok(Some(m)) => Ok(m),
                        Ok(None) => Err("the desktop left".to_owned()),
                        Err(e) => Err(e.to_string()),
                    };
                    let end = m.is_err();
                    if tx.send(m).is_err() || end {
                        break;
                    }
                }
            })?;
        Ok(RemoteClient {
            stream,
            inbox,
            reader: Some(reader),
            setup: None,
            decoder: None,
            pending: VecDeque::new(),
            waiting_key: true,
            sent: VecDeque::with_capacity(REMEMBERED),
            haptics: Vec::new(),
            closed: None,
            stats: ClientStats::default(),
            latency_sum: 0.0,
        })
    }

    pub fn stats(&self) -> ClientStats {
        self.stats
    }

    /// Why the link closed, once it has.
    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    /// Sends where the headset will be at the frame it shows next.
    pub fn send_tracking(&mut self, tracking: &Tracking) -> Result<(), RemoteError> {
        if self.sent.len() == REMEMBERED {
            self.sent.pop_front();
        }
        self.sent.push_back((tracking.seq, Instant::now()));
        self.stream
            .write_all(&Message::Tracking(Box::new(*tracking)).encode())?;
        Ok(())
    }

    /// The pulses the desktop asked for since the last call.
    pub fn haptics(&mut self) -> Vec<Haptic> {
        std::mem::take(&mut self.haptics)
    }

    /// Takes what the desktop sent, waiting up to `wait` for a frame, and
    /// hands out the newest decoded: `None` where none came. An error once
    /// the link has closed.
    pub fn poll(&mut self, wait: Duration) -> Result<Option<RemoteFrame<'_>>, RemoteError> {
        let deadline = Instant::now() + wait;
        // Everything already here, then up to the deadline for a frame.
        loop {
            let m = if self.pending.is_empty() {
                match self
                    .inbox
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                {
                    Ok(m) => m,
                    Err(RecvTimeoutError::Timeout) => break,
                    Err(RecvTimeoutError::Disconnected) => Err("the link closed".to_owned()),
                }
            } else {
                match self.inbox.try_recv() {
                    Ok(m) => m,
                    Err(_) => break,
                }
            };
            match m {
                Ok(m) => self.take(m)?,
                Err(why) => {
                    self.closed.get_or_insert(why.clone());
                    return Err(RemoteError::Closed(why));
                }
            }
        }
        self.newest(deadline)
    }

    fn take(&mut self, m: Message) -> Result<(), RemoteError> {
        match m {
            Message::Setup(s) => {
                if self.setup.as_ref() != Some(&s) {
                    let format = StreamFormat {
                        codec: s.codec,
                        width: s.width,
                        height: s.height,
                        transfer: s.transfer,
                        sets: s.sets.clone(),
                    };
                    self.decoder = Some(StreamDecoder::new(format)?);
                    self.pending.clear();
                    self.waiting_key = true;
                    self.setup = Some(s);
                }
            }
            Message::Frame(f) => self.decode(f)?,
            Message::Haptic(h) => self.haptics.push(h),
            _ => {}
        }
        Ok(())
    }

    fn decode(&mut self, f: Frame) -> Result<(), RemoteError> {
        self.stats.bytes += f.data.len() as u64;
        let Some(decoder) = self.decoder.as_mut() else {
            return Ok(());
        };
        if self.waiting_key && !f.keyframe {
            return Ok(());
        }
        self.waiting_key = false;
        let packet = Packet {
            data: f.data,
            pts: Duration::from_nanos(f.pts_ns),
            keyframe: f.keyframe,
        };
        match decoder.push(&packet) {
            Ok(()) => {
                self.pending.push_back(Meta {
                    pts_ns: f.pts_ns,
                    seq: f.seq,
                    time: f.time,
                    views: f.views,
                });
                Ok(())
            }
            Err(VideoError::Decode(_)) => self.lost(),
            Err(e) => Err(e.into()),
        }
    }

    /// The picture is lost: decode again from the next keyframe.
    fn lost(&mut self) -> Result<(), RemoteError> {
        Self::lose(
            &mut self.stream,
            &mut self.waiting_key,
            &mut self.pending,
            &mut self.stats,
        )
    }

    /// [`lost`](Self::lost), on the fields it touches (the decoder may be
    /// lent out meanwhile).
    fn lose(
        stream: &mut TcpStream,
        waiting_key: &mut bool,
        pending: &mut VecDeque<Meta>,
        stats: &mut ClientStats,
    ) -> Result<(), RemoteError> {
        *waiting_key = true;
        pending.clear();
        stats.keyframes_asked += 1;
        stream.write_all(&Message::KeyframeWanted.encode())?;
        Ok(())
    }

    /// The newest picture decoded, those before it passed over.
    fn newest(&mut self, deadline: Instant) -> Result<Option<RemoteFrame<'_>>, RemoteError> {
        if self.pending.is_empty() {
            return Ok(None);
        }
        // All but the last pushed, where they are decoded already.
        while self.pending.len() > 1 {
            let decoder = self.decoder.as_mut().expect("frames pushed into it");
            match decoder.next_frame() {
                Ok(Some(f)) => {
                    let pts = f.pts.as_nanos() as u64;
                    self.stats.decoded += 1;
                    self.settle(pts);
                }
                Ok(None) => break,
                Err(VideoError::Decode(_)) => {
                    self.lost()?;
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        let decoder = self.decoder.as_mut().expect("frames pushed into it");
        let frame = match decoder.wait_frame(wait) {
            Ok(Some(f)) => f,
            Ok(None) => return Ok(None),
            Err(VideoError::Decode(_)) => {
                Self::lose(
                    &mut self.stream,
                    &mut self.waiting_key,
                    &mut self.pending,
                    &mut self.stats,
                )?;
                return Ok(None);
            }
            Err(e) => return Err(e.into()),
        };
        let pts = frame.pts.as_nanos() as u64;
        // Which push it is: the first waiting at or after its time.
        let mut meta = None;
        while let Some(m) = self.pending.front().copied() {
            if m.pts_ns > pts + 500 {
                break;
            }
            self.pending.pop_front();
            meta = Some(m);
        }
        let meta = meta.unwrap_or(Meta {
            pts_ns: pts,
            seq: 0,
            time: 0,
            views: [View::default(); 2],
        });
        let latency = self
            .sent
            .iter()
            .rev()
            .find(|(seq, _)| *seq == meta.seq)
            .map(|(_, at)| at.elapsed());
        self.stats.decoded += 1;
        self.stats.shown += 1;
        if let Some(l) = latency {
            self.latency_sum += l.as_secs_f64() * 1e3;
            self.stats.mean_latency_ms = self.latency_sum / self.stats.shown as f64;
        }
        Ok(Some(RemoteFrame {
            picture: frame.picture,
            seq: meta.seq,
            time: meta.time,
            views: meta.views,
            latency,
        }))
    }

    /// Lets go of the waiting pushes up to the picture at `pts`.
    fn settle(&mut self, pts: u64) {
        while self.pending.front().is_some_and(|m| m.pts_ns <= pts + 500) {
            self.pending.pop_front();
        }
    }
}

impl Drop for RemoteClient {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
        if let Some(t) = self.reader.take() {
            // The reader may be blocked handing over a message: take what
            // it has until it sees the closed socket and ends.
            while !t.is_finished() {
                while self.inbox.try_recv().is_ok() {}
                std::thread::sleep(Duration::from_millis(1));
            }
            let _ = t.join();
        }
    }
}
