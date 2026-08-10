//! The messages between the headset and the desktop, and how they lie on
//! the wire: each is its length (four bytes), its kind (one), then its
//! body, every number little-endian.
//!
//! The headset opens with [`Hello`]; the desktop answers with the stream's
//! setup once its encoder has made the parameter sets, and again whenever
//! they change. The headset then sends its [`Tracking`] each frame and the
//! desktop a coded frame for each it draws, naming the tracking it drew
//! with. Either side may send at any time: the headset asks for a keyframe
//! after it lost its picture, the desktop pulses a controller.

use std::io::{self, Read};

use viso_math::{Quat, Vec2, Vec3};
use viso_video::{Codec, ParameterSets, Transfer};
use viso_xr::{Controller, Fov, Hand, HandJoints, Input, JOINTS, Joint, Pose};

/// The protocol's version: a peer of another one is refused.
pub const VERSION: u16 = 1;
const MAGIC: [u8; 4] = *b"VXRS";
/// The largest message taken: a 4K keyframe fits many times over.
const MAX_MESSAGE: usize = 64 << 20;

/// Where one eye was when its picture was drawn: its pose and frustum.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct View {
    pub pose: Pose,
    pub fov: Fov,
}

/// The headset as of a frame it will show: where the head and each eye
/// are predicted to be at `time`, and what the user holds.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Tracking {
    /// Counts up a frame; a coded frame names the one it was drawn for.
    pub seq: u32,
    /// When the frame is predicted to be shown, in the headset runtime's
    /// clock, nanoseconds.
    pub time: i64,
    pub head: Pose,
    pub views: [View; 2],
    pub input: Input,
}

/// What the headset asks for as it connects.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Hello {
    /// One eye's picture, in pixels: the stream carries both side by side.
    pub eye_size: [u32; 2],
    /// The display's frames a second.
    pub refresh: f32,
    /// Whether it decodes HEVC; H.264 it always does.
    pub hevc: bool,
    /// Whether it shows HDR (10-bit HEVC).
    pub hdr: bool,
}

/// A pulse the desktop asks a controller for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Haptic {
    pub hand: Hand,
    /// 0 to 1.
    pub amplitude: f32,
    pub seconds: f32,
    /// The runtime's own where `None`.
    pub frequency: Option<f32>,
}

/// The stream as the desktop codes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Setup {
    pub codec: Codec,
    /// Both eyes side by side: twice an eye's width.
    pub width: u32,
    pub height: u32,
    pub transfer: Transfer,
    pub sets: ParameterSets,
}

/// One coded frame: the tracking it was drawn for and the views it shows.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Frame {
    pub seq: u32,
    pub time: i64,
    pub views: [View; 2],
    pub pts_ns: u64,
    pub keyframe: bool,
    /// Length-prefixed NAL units.
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Message {
    Hello(Hello),
    Setup(Setup),
    Tracking(Box<Tracking>),
    Frame(Frame),
    KeyframeWanted,
    Haptic(Haptic),
}

mod kind {
    pub const HELLO: u8 = 1;
    pub const SETUP: u8 = 2;
    pub const TRACKING: u8 = 3;
    pub const FRAME: u8 = 4;
    pub const KEYFRAME_WANTED: u8 = 5;
    pub const HAPTIC: u8 = 6;
}

/// A message's body as it is written.
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn i64(&mut self, v: i64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bool(&mut self, v: bool) {
        self.u8(u8::from(v));
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len() as u32);
        self.0.extend_from_slice(v);
    }
    fn vec3(&mut self, v: Vec3) {
        for c in [v.x, v.y, v.z] {
            self.f32(c);
        }
    }
    fn pose(&mut self, p: Pose) {
        self.vec3(p.position);
        let q = p.orientation;
        for c in [q.x, q.y, q.z, q.w] {
            self.f32(c);
        }
    }
    fn maybe_pose(&mut self, p: Option<Pose>) {
        self.bool(p.is_some());
        self.pose(p.unwrap_or_default());
    }
    fn fov(&mut self, f: Fov) {
        for c in [f.left, f.right, f.down, f.up] {
            self.f32(c);
        }
    }
    fn view(&mut self, v: View) {
        self.pose(v.pose);
        self.fov(v.fov);
    }
    fn controller(&mut self, c: &Controller) {
        self.bool(c.active);
        self.maybe_pose(c.grip);
        self.maybe_pose(c.aim);
        self.f32(c.trigger);
        self.f32(c.squeeze);
        self.f32(c.thumbstick.x);
        self.f32(c.thumbstick.y);
        let buttons = [c.select, c.thumbstick_click, c.primary, c.secondary, c.menu];
        self.u8(buttons
            .iter()
            .enumerate()
            .fold(0, |b, (i, &on)| b | (u8::from(on) << i)));
    }
    fn hand(&mut self, h: &HandJoints) {
        self.bool(h.active);
        if h.active {
            for j in &h.joints {
                self.pose(j.pose);
                self.f32(j.radius);
                self.bool(j.tracked);
            }
        }
    }
}

/// A message's body as it is read; short reads are errors.
struct In<'a>(&'a [u8]);

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what.to_owned())
}

impl In<'_> {
    fn take(&mut self, n: usize) -> io::Result<&[u8]> {
        if self.0.len() < n {
            return Err(bad("a message ended early"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }
    fn u8(&mut self) -> io::Result<u8> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> io::Result<u16> {
        Ok(u16::from_le_bytes(self.array()?))
    }
    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }
    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }
    fn i64(&mut self) -> io::Result<i64> {
        Ok(i64::from_le_bytes(self.array()?))
    }
    fn f32(&mut self) -> io::Result<f32> {
        let v = f32::from_le_bytes(self.array()?);
        if v.is_finite() {
            Ok(v)
        } else {
            Err(bad("a number that is not finite"))
        }
    }
    fn bool(&mut self) -> io::Result<bool> {
        Ok(self.u8()? != 0)
    }
    fn bytes(&mut self) -> io::Result<Vec<u8>> {
        let n = self.u32()? as usize;
        Ok(self.take(n)?.to_vec())
    }
    fn vec3(&mut self) -> io::Result<Vec3> {
        Ok(Vec3::new(self.f32()?, self.f32()?, self.f32()?))
    }
    fn pose(&mut self) -> io::Result<Pose> {
        let position = self.vec3()?;
        let (x, y, z, w) = (self.f32()?, self.f32()?, self.f32()?, self.f32()?);
        Ok(Pose {
            position,
            orientation: Quat { x, y, z, w },
        })
    }
    fn maybe_pose(&mut self) -> io::Result<Option<Pose>> {
        let some = self.bool()?;
        let p = self.pose()?;
        Ok(some.then_some(p))
    }
    fn fov(&mut self) -> io::Result<Fov> {
        Ok(Fov {
            left: self.f32()?,
            right: self.f32()?,
            down: self.f32()?,
            up: self.f32()?,
        })
    }
    fn view(&mut self) -> io::Result<View> {
        Ok(View {
            pose: self.pose()?,
            fov: self.fov()?,
        })
    }
    fn controller(&mut self) -> io::Result<Controller> {
        let active = self.bool()?;
        let grip = self.maybe_pose()?;
        let aim = self.maybe_pose()?;
        let trigger = self.f32()?;
        let squeeze = self.f32()?;
        let thumbstick = Vec2::new(self.f32()?, self.f32()?);
        let b = self.u8()?;
        let on = |i: u8| b >> i & 1 == 1;
        Ok(Controller {
            active,
            grip,
            aim,
            select: on(0),
            trigger,
            squeeze,
            thumbstick,
            thumbstick_click: on(1),
            primary: on(2),
            secondary: on(3),
            menu: on(4),
        })
    }
    fn hand(&mut self) -> io::Result<HandJoints> {
        let mut h = HandJoints {
            active: self.bool()?,
            ..HandJoints::default()
        };
        if h.active {
            for j in h.joints.iter_mut().take(JOINTS) {
                *j = Joint {
                    pose: self.pose()?,
                    radius: self.f32()?,
                    tracked: self.bool()?,
                };
            }
        }
        Ok(h)
    }
}

fn codec_byte(c: Codec) -> u8 {
    match c {
        Codec::Hevc => 2,
        _ => 1,
    }
}

fn transfer_byte(t: Transfer) -> u8 {
    match t {
        Transfer::Sdr => 0,
        Transfer::Pq => 1,
        Transfer::Hlg => 2,
    }
}

impl Message {
    /// The message as it lies on the wire, its length first.
    pub(crate) fn encode(&self) -> Vec<u8> {
        let mut o = Out(vec![0; 4]);
        match self {
            Message::Hello(h) => {
                o.u8(kind::HELLO);
                o.0.extend_from_slice(&MAGIC);
                o.u16(VERSION);
                o.u32(h.eye_size[0]);
                o.u32(h.eye_size[1]);
                o.f32(h.refresh);
                o.bool(h.hevc);
                o.bool(h.hdr);
            }
            Message::Setup(s) => {
                o.u8(kind::SETUP);
                o.u8(codec_byte(s.codec));
                o.u32(s.width);
                o.u32(s.height);
                o.u8(transfer_byte(s.transfer));
                o.bytes(s.sets.vps.as_deref().unwrap_or(&[]));
                o.bytes(&s.sets.sps);
                o.bytes(&s.sets.pps);
            }
            Message::Tracking(t) => {
                o.u8(kind::TRACKING);
                o.u32(t.seq);
                o.i64(t.time);
                o.pose(t.head);
                for v in t.views {
                    o.view(v);
                }
                for c in &t.input.controllers {
                    o.controller(c);
                }
                for h in &t.input.hands {
                    o.hand(h);
                }
            }
            Message::Frame(f) => {
                o.u8(kind::FRAME);
                o.u32(f.seq);
                o.i64(f.time);
                for v in f.views {
                    o.view(v);
                }
                o.u64(f.pts_ns);
                o.bool(f.keyframe);
                o.bytes(&f.data);
            }
            Message::KeyframeWanted => o.u8(kind::KEYFRAME_WANTED),
            Message::Haptic(h) => {
                o.u8(kind::HAPTIC);
                o.u8(h.hand as u8);
                o.f32(h.amplitude);
                o.f32(h.seconds);
                o.f32(h.frequency.unwrap_or(0.0));
            }
        }
        let n = (o.0.len() - 4) as u32;
        o.0[..4].copy_from_slice(&n.to_le_bytes());
        o.0
    }

    /// The message whose kind and body `body` holds.
    pub(crate) fn decode(body: &[u8]) -> io::Result<Message> {
        let mut i = In(body);
        let m = match i.u8()? {
            kind::HELLO => {
                if i.array::<4>()? != MAGIC {
                    return Err(bad("not a remote headset"));
                }
                let version = i.u16()?;
                if version != VERSION {
                    return Err(bad(&format!("protocol version {version}, not {VERSION}")));
                }
                Message::Hello(Hello {
                    eye_size: [i.u32()?, i.u32()?],
                    refresh: i.f32()?,
                    hevc: i.bool()?,
                    hdr: i.bool()?,
                })
            }
            kind::SETUP => {
                let codec = match i.u8()? {
                    2 => Codec::Hevc,
                    1 => Codec::H264,
                    _ => return Err(bad("an unknown codec")),
                };
                let (width, height) = (i.u32()?, i.u32()?);
                let transfer = match i.u8()? {
                    0 => Transfer::Sdr,
                    1 => Transfer::Pq,
                    2 => Transfer::Hlg,
                    _ => return Err(bad("an unknown transfer")),
                };
                let vps = i.bytes()?;
                Message::Setup(Setup {
                    codec,
                    width,
                    height,
                    transfer,
                    sets: ParameterSets {
                        vps: (!vps.is_empty()).then_some(vps),
                        sps: i.bytes()?,
                        pps: i.bytes()?,
                    },
                })
            }
            kind::TRACKING => {
                let seq = i.u32()?;
                let time = i.i64()?;
                let head = i.pose()?;
                let views = [i.view()?, i.view()?];
                let controllers = [i.controller()?, i.controller()?];
                let hands = [i.hand()?, i.hand()?];
                Message::Tracking(Box::new(Tracking {
                    seq,
                    time,
                    head,
                    views,
                    input: Input { controllers, hands },
                }))
            }
            kind::FRAME => Message::Frame(Frame {
                seq: i.u32()?,
                time: i.i64()?,
                views: [i.view()?, i.view()?],
                pts_ns: i.u64()?,
                keyframe: i.bool()?,
                data: i.bytes()?,
            }),
            kind::KEYFRAME_WANTED => Message::KeyframeWanted,
            kind::HAPTIC => {
                let hand = if i.u8()? == 1 {
                    Hand::Right
                } else {
                    Hand::Left
                };
                let amplitude = i.f32()?;
                let seconds = i.f32()?;
                let frequency = i.f32()?;
                Message::Haptic(Haptic {
                    hand,
                    amplitude,
                    seconds,
                    frequency: (frequency > 0.0).then_some(frequency),
                })
            }
            k => return Err(bad(&format!("an unknown message kind {k}"))),
        };
        if !i.0.is_empty() {
            return Err(bad("a message longer than its kind"));
        }
        Ok(m)
    }

    /// The next message `from` holds; `None` at a clean end.
    pub(crate) fn read(from: &mut impl Read, body: &mut Vec<u8>) -> io::Result<Option<Message>> {
        let mut head = [0u8; 4];
        match from.read_exact(&mut head) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
            Err(e) => return Err(e),
        }
        let n = u32::from_le_bytes(head) as usize;
        if n == 0 || n > MAX_MESSAGE {
            return Err(bad("a message of no or too great a length"));
        }
        body.resize(n, 0);
        from.read_exact(body)?;
        Message::decode(body).map(Some)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn round_trip(m: Message) {
        let bytes = m.encode();
        let mut body = Vec::new();
        let back = Message::read(&mut &bytes[..], &mut body).unwrap().unwrap();
        assert_eq!(back, m);
    }

    #[test]
    fn every_message_reads_back_as_written() {
        let pose = Pose {
            position: Vec3::new(0.1, 1.6, -0.2),
            orientation: Quat {
                x: 0.0,
                y: 0.3,
                z: 0.0,
                w: 0.954,
            },
        };
        let fov = Fov {
            left: -0.8,
            right: 0.7,
            down: -0.75,
            up: 0.8,
        };
        let view = View { pose, fov };
        round_trip(Message::Hello(Hello {
            eye_size: [1832, 1920],
            refresh: 90.0,
            hevc: true,
            hdr: false,
        }));
        round_trip(Message::Setup(Setup {
            codec: Codec::Hevc,
            width: 3664,
            height: 1920,
            transfer: Transfer::Pq,
            sets: ParameterSets {
                vps: Some(vec![0x40, 1]),
                sps: vec![0x42, 1, 2],
                pps: vec![0x44, 3],
            },
        }));
        let mut input = Input::default();
        input.controllers[1] = Controller {
            active: true,
            grip: Some(pose),
            aim: None,
            select: true,
            trigger: 0.75,
            squeeze: 0.25,
            thumbstick: Vec2::new(-0.5, 1.0),
            thumbstick_click: false,
            primary: true,
            secondary: false,
            menu: true,
        };
        input.hands[0].active = true;
        input.hands[0].joints[3] = Joint {
            pose,
            radius: 0.01,
            tracked: true,
        };
        round_trip(Message::Tracking(Box::new(Tracking {
            seq: 7,
            time: 123_456_789,
            head: pose,
            views: [view, View::default()],
            input,
        })));
        round_trip(Message::Frame(Frame {
            seq: 7,
            time: 123_456_789,
            views: [view, view],
            pts_ns: 99,
            keyframe: true,
            data: vec![0, 0, 0, 2, 0x65, 0x88],
        }));
        round_trip(Message::KeyframeWanted);
        round_trip(Message::Haptic(Haptic {
            hand: Hand::Right,
            amplitude: 0.5,
            seconds: 0.1,
            frequency: None,
        }));
    }

    #[test]
    fn a_short_or_strange_message_is_refused() {
        let bytes = Message::KeyframeWanted.encode();
        assert!(Message::decode(&bytes[4..]).is_ok());
        assert!(Message::decode(&[kind::FRAME, 1, 2]).is_err());
        assert!(Message::decode(&[99]).is_err());
        let mut hello = Message::Hello(Hello {
            eye_size: [1, 1],
            refresh: 60.0,
            hevc: false,
            hdr: false,
        })
        .encode();
        hello[9] = 9; // another version
        assert!(Message::decode(&hello[4..]).is_err());
        // A length past what is taken.
        let mut body = Vec::new();
        let huge = [0xff, 0xff, 0xff, 0x7f, 5];
        assert!(Message::read(&mut &huge[..], &mut body).is_err());
        // A clean end is no message.
        assert!(Message::read(&mut &[][..], &mut body).unwrap().is_none());
    }
}
