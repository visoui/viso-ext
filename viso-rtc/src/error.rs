//! What can go wrong with a call.

use std::fmt;

/// What a call's operations fail with.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// A session description the other side sent did not parse, or could
    /// not be taken in the state the call is in.
    Description(String),
    /// A candidate the other side sent did not parse.
    Candidate(String),
    /// An answer came with no offer of this side's waiting for it.
    NoOffer,
    /// An offer has nothing to carry yet: no channel and no track.
    NothingToOffer,
    /// The call closed.
    Closed,
    /// The data channel closed.
    ChannelClosed,
    /// A message longer than a data channel carries in one.
    TooLarge {
        /// The message's length, in bytes.
        len: usize,
        /// The longest a channel takes.
        max: usize,
    },
    /// No network to call over: no interface, or none it could bind.
    Network(String),
    /// An ICE server's URL did not parse, or names what the crate does not
    /// carry.
    Server(String),
    /// The WebRTC stack failed.
    Rtc(String),
    /// The device's sound could not be opened: no microphone, or it was
    /// not allowed.
    Audio(String),
    /// A track of pictures could not be set up.
    Video(String),
    /// Calls are not there on this target.
    Unsupported,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Description(why) => write!(f, "the session description failed: {why}"),
            Error::Candidate(why) => write!(f, "the candidate failed: {why}"),
            Error::NoOffer => f.write_str("an answer came with no offer waiting for it"),
            Error::NothingToOffer => f.write_str("there is nothing to offer: no channel, no track"),
            Error::Closed => f.write_str("the call closed"),
            Error::ChannelClosed => f.write_str("the data channel closed"),
            Error::TooLarge { len, max } => {
                write!(
                    f,
                    "a message of {len} bytes is longer than the {max} a channel takes"
                )
            }
            Error::Network(why) => write!(f, "no network to call over: {why}"),
            Error::Server(why) => write!(f, "the ICE server failed: {why}"),
            Error::Audio(why) => write!(f, "the call's sound failed: {why}"),
            Error::Video(why) => write!(f, "the call's pictures failed: {why}"),
            Error::Rtc(why) => write!(f, "WebRTC failed: {why}"),
            Error::Unsupported => f.write_str("calls are not there on this target"),
        }
    }
}

impl std::error::Error for Error {}

/// What a call's operations answer.
pub type Result<T, E = Error> = std::result::Result<T, E>;
