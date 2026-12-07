//! The signal connection: LiveKit's protobuf messages over a WebSocket,
//! one `SignalRequest` or `SignalResponse` a binary frame.

use livekit_protocol as proto;
use prost::Message as _;
use proto::signal_request::Message as Request;
use proto::signal_response::Message as Response;
use viso_net::{Client, Message, WebSocket};

use crate::{Error, Result};

/// The protocol version this client speaks.
pub(crate) const PROTOCOL: u32 = 16;

/// How the signal connection is opened.
pub(crate) struct Opening<'a> {
    pub(crate) url: &'a str,
    pub(crate) token: &'a str,
    pub(crate) auto_subscribe: bool,
    /// The session to resume.
    pub(crate) resume: Option<Resume<'a>>,
}

/// A session to resume: its participant's sid, and why it is.
#[derive(Clone, Copy)]
pub(crate) struct Resume<'a> {
    pub(crate) sid: &'a str,
    pub(crate) reason: proto::ReconnectReason,
}

/// The `/rtc` URL of the server at `url`, `ws`/`wss` or `http`/`https`.
pub(crate) fn url(opening: &Opening<'_>) -> String {
    let base = opening.url.trim_end_matches('/');
    let mut url = format!(
        "{base}/rtc?access_token={}&auto_subscribe={}&sdk=rust&version={}&protocol={PROTOCOL}&adaptive_stream=0",
        escape(opening.token),
        u8::from(opening.auto_subscribe),
        env!("CARGO_PKG_VERSION"),
    );
    if let Some(resume) = opening.resume {
        url.push_str("&reconnect=1&sid=");
        url.push_str(&escape(resume.sid));
        url.push_str(&format!("&reconnect_reason={}", resume.reason as i32));
    }
    url
}

/// `text` as a query value: everything but unreserved characters escaped.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// An open signal connection.
pub(crate) struct Signal {
    socket: WebSocket,
}

impl Signal {
    pub(crate) async fn open(client: &Client, opening: &Opening<'_>) -> Result<Signal> {
        Signal::connect(client, &url(opening)).await
    }

    /// Opens the connection at `url`, an `/rtc` one.
    pub(crate) async fn connect(client: &Client, url: &str) -> Result<Signal> {
        let socket = client
            .websocket(url)
            .connect()
            .await
            .map_err(|error| match error {
                viso_net::Error::Status(response) => Error::Refused {
                    status: response.status(),
                    reason: String::new(),
                },
                other => Error::Signal(other.to_string()),
            })?;
        Ok(Signal { socket })
    }

    pub(crate) async fn send(&self, message: Request) -> Result<()> {
        let request = proto::SignalRequest {
            message: Some(message),
        };
        self.socket
            .send(Message::Binary(request.encode_to_vec()))
            .await
            .map_err(|e| Error::Signal(e.to_string()))
    }

    /// The next message; `None` once the server closed the connection.
    /// Text frames, and messages of kinds this client does not know, are
    /// passed over.
    pub(crate) async fn receive(&mut self) -> Result<Option<Response>> {
        loop {
            let message = self
                .socket
                .receive()
                .await
                .map_err(|e| Error::Signal(e.to_string()))?;
            match message {
                None => return Ok(None),
                Some(Message::Binary(bytes)) => {
                    let response = proto::SignalResponse::decode(bytes.as_slice())
                        .map_err(|e| Error::Protocol(e.to_string()))?;
                    if let Some(message) = response.message {
                        return Ok(Some(message));
                    }
                }
                Some(Message::Text(_)) => {}
            }
        }
    }

    pub(crate) async fn close(self) {
        let _ = self.socket.close(1000, "").await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_url_carries_the_token_and_the_session_to_resume() {
        let opening = Opening {
            url: "wss://example.livekit.cloud/",
            token: "a.b+c",
            auto_subscribe: true,
            resume: None,
        };
        let joined = url(&opening);
        assert!(joined.starts_with("wss://example.livekit.cloud/rtc?access_token=a.b%2Bc&"));
        assert!(joined.contains("&auto_subscribe=1&"));
        assert!(joined.contains(&format!("&protocol={PROTOCOL}")));
        assert!(!joined.contains("reconnect"));
        let resumed = url(&Opening {
            resume: Some(Resume {
                sid: "PA_1",
                reason: proto::ReconnectReason::RrSignalDisconnected,
            }),
            ..opening
        });
        assert!(resumed.ends_with("&reconnect=1&sid=PA_1&reconnect_reason=1"));
    }
}
