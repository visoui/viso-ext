use crate::Response;

pub type Result<T> = std::result::Result<T, Error>;

/// Why a request got no answer the app takes.
#[derive(Debug)]
pub enum Error {
    /// The URL could not be read, as it says.
    Url(String),
    /// The device is not on a network.
    Offline,
    /// The server could not be reached: its name not found, the connection
    /// refused or lost, as the platform says.
    Connect(String),
    /// The connection's security failed: a certificate not trusted, a
    /// handshake refused, as the platform says.
    Tls(String),
    /// The request took longer than its timeout, or the server went quiet
    /// for longer than its read timeout.
    Timeout,
    /// The request was cancelled: its token, or its future dropped.
    Cancelled,
    /// The server answered with a status the client does not take, as
    /// 404 or 500 by default; the response is there to read.
    Status(Box<Response>),
    /// A body could not be written or read in the format asked, as it says.
    Body(String),
    /// The WebSocket closed, with the code and reason it closed with.
    Closed(u16, String),
    /// The WebTransport session closed, by either side, with the code and
    /// reason it closed with.
    SessionClosed(u32, String),
    /// A WebTransport stream was reset by the side sending it, or stopped
    /// by the side reading it, with this code.
    Reset(u32),
    /// The platform's network stack failed, as it says.
    Platform(String),
    /// This platform has no network stack here.
    Unsupported,
}

impl Error {
    /// The status of a response the client did not take.
    pub fn status(&self) -> Option<u16> {
        match self {
            Error::Status(response) => Some(response.status()),
            _ => None,
        }
    }

    /// Whether trying again may get through: the network, the server's
    /// reach, a timeout, or a server busy or between deploys.
    pub fn is_transient(&self) -> bool {
        match self {
            Error::Offline | Error::Connect(_) | Error::Timeout => true,
            Error::Status(response) => matches!(response.status(), 429 | 502 | 503 | 504),
            _ => false,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Url(said) => write!(f, "the URL could not be read: {said}"),
            Error::Offline => f.write_str("the device is offline"),
            Error::Connect(said) => write!(f, "the server could not be reached: {said}"),
            Error::Tls(said) => write!(f, "the connection is not secure: {said}"),
            Error::Timeout => f.write_str("the request timed out"),
            Error::Cancelled => f.write_str("the request was cancelled"),
            Error::Status(response) => write!(f, "the server answered {}", response.status()),
            Error::Body(said) => write!(f, "the body could not be read or written: {said}"),
            Error::Closed(code, reason) => write!(f, "the socket closed: {code} {reason}"),
            Error::SessionClosed(code, reason) => write!(f, "the session closed: {code} {reason}"),
            Error::Reset(code) => write!(f, "the stream was reset: {code}"),
            Error::Platform(said) => write!(f, "the network failed: {said}"),
            Error::Unsupported => f.write_str("there is no network here"),
        }
    }
}

impl std::error::Error for Error {}
