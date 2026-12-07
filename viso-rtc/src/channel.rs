//! Data channels: messages between the two sides of a call.

use std::future::poll_fn;

use crate::{Result, backend};

/// How a data channel delivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Delivery {
    /// Every message, in the order sent.
    #[default]
    Ordered,
    /// Every message, as soon as it arrives, in any order.
    Unordered,
    /// Each message once, in any order, never sent again: a lost one stays
    /// lost. For state that the next message replaces anyway. A channel
    /// the other side opened partly reliable is taken as this.
    Unreliable,
}

/// A data channel message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Message {
    /// Text.
    Text(String),
    /// Bytes.
    Binary(Vec<u8>),
}

impl Message {
    /// Its bytes, the text's in UTF-8.
    pub fn as_bytes(&self) -> &[u8] {
        match self {
            Message::Text(text) => text.as_bytes(),
            Message::Binary(bytes) => bytes,
        }
    }
}

impl From<&str> for Message {
    fn from(text: &str) -> Message {
        Message::Text(text.to_owned())
    }
}

impl From<String> for Message {
    fn from(text: String) -> Message {
        Message::Text(text)
    }
}

impl From<&[u8]> for Message {
    fn from(bytes: &[u8]) -> Message {
        Message::Binary(bytes.to_vec())
    }
}

impl From<Vec<u8>> for Message {
    fn from(bytes: Vec<u8>) -> Message {
        Message::Binary(bytes)
    }
}

/// A data channel of a call: messages to and from the other side. Clones
/// share it, so one task may send while another receives.
#[derive(Clone)]
pub struct DataChannel {
    channel: backend::Channel,
}

impl std::fmt::Debug for DataChannel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DataChannel")
            .field("label", &self.label())
            .field("delivery", &self.delivery())
            .finish_non_exhaustive()
    }
}

impl DataChannel {
    /// The longest message a channel carries, in bytes, as browsers take
    /// it.
    pub const MAX_MESSAGE: usize = 256 * 1024;

    pub(crate) fn new(channel: backend::Channel) -> DataChannel {
        DataChannel { channel }
    }

    /// Its name, as it was opened with.
    pub fn label(&self) -> String {
        self.channel.label()
    }

    /// How it delivers.
    pub fn delivery(&self) -> Delivery {
        self.channel.delivery()
    }

    /// Whether it is open: sending goes out now, not once it opened.
    pub fn is_open(&self) -> bool {
        self.channel.is_open()
    }

    /// Sends `message`, waiting for the channel to open and, while what it
    /// holds unsent is more than it takes, for room. Fails past
    /// [`MAX_MESSAGE`](Self::MAX_MESSAGE) bytes.
    pub async fn send(&self, message: impl Into<Message>) -> Result<()> {
        let message = message.into();
        poll_fn(|cx| self.channel.poll_send(&message, cx)).await
    }

    /// The next message; `None` once the channel closed and every message
    /// before was taken.
    pub async fn receive(&self) -> Option<Message> {
        poll_fn(|cx| self.channel.poll_receive(cx)).await
    }

    /// How many bytes it holds that the other side has not taken yet.
    pub fn buffered(&self) -> usize {
        self.channel.buffered()
    }

    /// Closes it on both sides; the call stays up.
    pub fn close(&self) {
        self.channel.close();
    }
}
