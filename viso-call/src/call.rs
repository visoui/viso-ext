//! What a call is to the system: its id, who is on the other end, which
//! way it goes, and where it stands.

use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::sync::atomic::{AtomicU64, Ordering};

/// A call's id: a UUID, as CallKit and the app's server know it.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CallId(String);

impl CallId {
    /// A new random id (UUID version 4).
    #[allow(clippy::new_without_default)]
    pub fn new() -> CallId {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let n = COUNT.fetch_add(1, Ordering::Relaxed);
        // Each `RandomState` is keyed afresh from the system's randomness.
        let high = RandomState::new().hash_one(n);
        let low = RandomState::new().hash_one(n ^ high);
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&high.to_be_bytes());
        bytes[8..].copy_from_slice(&low.to_be_bytes());
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        CallId::from_bytes(bytes)
    }

    /// The id `text` names, a UUID in any case (`8-4-4-4-12` hex digits);
    /// `None` where it is not one.
    pub fn parse(text: &str) -> Option<CallId> {
        let text = text.trim();
        let groups: Vec<&str> = text.split('-').collect();
        let lengths = [8, 4, 4, 4, 12];
        let valid = groups.len() == lengths.len()
            && groups
                .iter()
                .zip(lengths)
                .all(|(g, n)| g.len() == n && g.bytes().all(|b| b.is_ascii_hexdigit()));
        valid.then(|| CallId(text.to_ascii_lowercase()))
    }

    /// The id of the UUID's 16 bytes.
    pub fn from_bytes(bytes: [u8; 16]) -> CallId {
        let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
        CallId(format!(
            "{}-{}-{}-{}-{}",
            &hex[..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..]
        ))
    }

    /// The UUID's 16 bytes.
    pub fn to_bytes(&self) -> [u8; 16] {
        let hex: Vec<u8> = self.0.bytes().filter(|b| *b != b'-').collect();
        let mut bytes = [0u8; 16];
        for (byte, pair) in bytes.iter_mut().zip(hex.chunks(2)) {
            let digit = |c: u8| (c as char).to_digit(16).unwrap_or(0) as u8;
            *byte = digit(pair[0]) << 4 | digit(pair[1]);
        }
        bytes
    }

    /// The UUID in lowercase hex, with its dashes.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CallId({})", self.0)
    }
}

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What the other end is known by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum HandleKind {
    /// The app's own: a user name, an id.
    #[default]
    Generic,
    /// A phone number.
    Phone,
    /// An email address.
    Email,
}

impl HandleKind {
    /// Its name in a pushed call: `generic`, `phone`, `email`.
    pub fn as_str(self) -> &'static str {
        match self {
            HandleKind::Generic => "generic",
            HandleKind::Phone => "phone",
            HandleKind::Email => "email",
        }
    }

    /// The kind `name` names; generic where it names none.
    pub fn from_name(name: &str) -> HandleKind {
        match name {
            "phone" => HandleKind::Phone,
            "email" => HandleKind::Email,
            _ => HandleKind::Generic,
        }
    }
}

/// The other end of a call: what the system shows, and what a call back
/// from the system's call log dials.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Handle {
    pub kind: HandleKind,
    pub value: String,
}

impl Handle {
    /// One of the app's own, a user's id say.
    pub fn generic(value: impl Into<String>) -> Handle {
        Handle {
            kind: HandleKind::Generic,
            value: value.into(),
        }
    }

    pub fn phone(value: impl Into<String>) -> Handle {
        Handle {
            kind: HandleKind::Phone,
            value: value.into(),
        }
    }

    pub fn email(value: impl Into<String>) -> Handle {
        Handle {
            kind: HandleKind::Email,
            value: value.into(),
        }
    }
}

/// A call coming in, for the system to ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingCall {
    pub id: CallId,
    pub handle: Handle,
    /// The name shown; the handle's value where none.
    pub name: Option<String>,
    /// Whether it is a video call.
    pub video: bool,
}

impl IncomingCall {
    pub fn new(id: CallId, handle: Handle) -> IncomingCall {
        IncomingCall {
            id,
            handle,
            name: None,
            video: false,
        }
    }

    pub fn name(mut self, name: impl Into<String>) -> IncomingCall {
        self.name = Some(name.into());
        self
    }

    pub fn video(mut self, video: bool) -> IncomingCall {
        self.video = video;
        self
    }
}

/// A call this side places, for the system to know of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutgoingCall {
    pub id: CallId,
    pub handle: Handle,
    /// The name shown; the handle's value where none.
    pub name: Option<String>,
    /// Whether it is a video call.
    pub video: bool,
}

impl OutgoingCall {
    pub fn new(id: CallId, handle: Handle) -> OutgoingCall {
        OutgoingCall {
            id,
            handle,
            name: None,
            video: false,
        }
    }

    pub fn name(mut self, name: impl Into<String>) -> OutgoingCall {
        self.name = Some(name.into());
        self
    }

    pub fn video(mut self, video: bool) -> OutgoingCall {
        self.video = video;
        self
    }
}

/// Why a call ended without this side's user ending it, as the system
/// tells the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EndReason {
    /// The other side hung up, or declined.
    RemoteEnded,
    /// No one answered.
    Unanswered,
    /// It could not go on: the network, the server.
    Failed,
    /// The user answered it on another device.
    AnsweredElsewhere,
    /// The user declined it on another device.
    DeclinedElsewhere,
}

/// Where a call stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CallState {
    /// Coming in, not answered yet.
    Ringing,
    /// Placed, the other side not reached yet.
    Dialing,
    /// Answered, or reached, the media still to connect.
    Connecting,
    /// Under way.
    Connected,
    /// Over.
    Ended,
}

/// A call the system knows of, as it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallInfo {
    pub id: CallId,
    pub handle: Handle,
    pub name: Option<String>,
    pub video: bool,
    /// Whether it came in.
    pub incoming: bool,
    pub state: CallState,
    pub muted: bool,
    pub held: bool,
}

/// What the system, or the user through it, did to a call: what the app
/// acts on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallEvent {
    /// A call came in by a push and rings: the app connects to it, its
    /// signaling waiting for the user's answer. `data` is the push's
    /// payload, as JSON.
    Pushed { call: IncomingCall, data: String },
    /// The user answered the call: the app connects its media, then says
    /// it is [`connected`](crate::Calls::connected).
    Answered(CallId),
    /// The user declined the call while it rang.
    Declined(CallId),
    /// The user ended the call.
    Ended(CallId),
    /// The call rang out: the system gave up on it unanswered (it timed
    /// out, do-not-disturb kept it from ringing, the process that rang it
    /// went), as it does a call a push rang while the app was not up to
    /// end it. The system's end of a call no longer ringing is told as
    /// [`Ended`](CallEvent::Ended).
    Missed(CallId),
    /// The system let the call placed go ahead: the app reaches the other
    /// side, saying it is [`connecting`](crate::Calls::connecting) and
    /// then [`connected`](crate::Calls::connected).
    Started(CallId),
    /// The call's microphone is muted, or not, as the user asked.
    Muted(CallId, bool),
    /// The call is held, or taken back.
    Held(CallId, bool),
    /// The user pressed `digits` on the system's keypad.
    Digits(CallId, String),
    /// The call's sound may start: the app opens its streams. iOS gives it
    /// once the system has the audio session ready; elsewhere it comes as
    /// the call is answered or started.
    AudioStarted,
    /// The call's sound is over: the app closes its streams.
    AudioStopped,
    /// The user asked the system to call `handle` (from its call log, a
    /// contact): the app places the call with
    /// [`start_outgoing`](crate::Calls::start_outgoing).
    Dial { handle: Handle, video: bool },
    /// The token pushes of calls go to changed: the app sends it to its
    /// server.
    PushToken(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_uuids_that_go_back_and_forth() {
        let id = CallId::new();
        assert_eq!(CallId::parse(id.as_str()), Some(id.clone()));
        assert_eq!(CallId::from_bytes(id.to_bytes()), id);
        assert_eq!(&id.as_str()[14..15], "4");
        assert!(matches!(&id.as_str()[19..20], "8" | "9" | "a" | "b"));
        assert_ne!(CallId::new(), id);
        let named = CallId::parse("6BA7B810-9DAD-11D1-80B4-00C04FD430C8").unwrap();
        assert_eq!(named.as_str(), "6ba7b810-9dad-11d1-80b4-00c04fd430c8");
        assert_eq!(named.to_bytes()[0], 0x6b);
        assert_eq!(CallId::parse("6ba7b810-9dad-11d1-80b4"), None);
        assert_eq!(CallId::parse("6ba7b810-9dad-11d1-80b4-00c04fd430cz"), None);
    }
}
