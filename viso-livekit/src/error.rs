//! What can go wrong in a room.

use std::fmt;

/// What a room's operations fail with.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The server could not be reached, or its signaling failed.
    Signal(String),
    /// The server refused to let this participant in, as its status
    /// and body say: a token expired or for another room, say.
    Refused { status: u16, reason: String },
    /// The server sent what does not parse, or answers out of turn.
    Protocol(String),
    /// A connection to the server's media failed.
    Rtc(viso_rtc::Error),
    /// The server did not answer in time.
    Timeout,
    /// The room was left, by this side or by the server.
    Disconnected,
    /// The token does not let this participant do that.
    NotAllowed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Signal(why) => write!(f, "the room's signaling failed: {why}"),
            Error::Refused { status, reason } => {
                write!(f, "the server refused the participant ({status}): {reason}")
            }
            Error::Protocol(why) => write!(f, "the server sent what was not expected: {why}"),
            Error::Rtc(error) => write!(f, "the room's media failed: {error}"),
            Error::Timeout => f.write_str("the server did not answer in time"),
            Error::Disconnected => f.write_str("the room was left"),
            Error::NotAllowed(what) => write!(f, "the token does not allow {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<viso_rtc::Error> for Error {
    fn from(error: viso_rtc::Error) -> Error {
        Error::Rtc(error)
    }
}

/// What a room's operations answer.
pub type Result<T, E = Error> = std::result::Result<T, E>;
