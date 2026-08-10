//! Why reading or writing tiles failed.

use std::fmt;

use viso_common::ServiceError;

pub type Result<T> = std::result::Result<T, Error>;

/// What went wrong with an archive, a source or a download.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// The file could not be read or written.
    Io(std::io::Error),
    /// The data is not what its format says, as described.
    Format(String),
    /// The archive uses a feature this crate does not read, as named.
    Unsupported(String),
    /// The request failed on the network or at the server.
    Net(viso_net::Error),
    /// The work was cancelled before it finished.
    Cancelled,
}

impl Error {
    pub(crate) fn format(what: impl Into<String>) -> Error {
        Error::Format(what.into())
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(error) => write!(f, "i/o: {error}"),
            Error::Format(what) => write!(f, "bad data: {what}"),
            Error::Unsupported(what) => write!(f, "not supported: {what}"),
            Error::Net(error) => write!(f, "network: {error}"),
            Error::Cancelled => f.write_str("cancelled"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Error {
        Error::Io(error)
    }
}

impl From<viso_net::Error> for Error {
    fn from(error: viso_net::Error) -> Error {
        match error {
            viso_net::Error::Cancelled => Error::Cancelled,
            error => Error::Net(error),
        }
    }
}

impl From<ServiceError> for Error {
    fn from(error: ServiceError) -> Error {
        match error {
            ServiceError::Cancelled => Error::Cancelled,
            ServiceError::Unsupported => Error::Unsupported("this platform".into()),
            error => Error::Format(error.to_string()),
        }
    }
}

impl From<Error> for ServiceError {
    fn from(error: Error) -> ServiceError {
        match error {
            Error::Cancelled => ServiceError::Cancelled,
            Error::Net(viso_net::Error::Timeout) => ServiceError::TimedOut,
            Error::Net(viso_net::Error::Unsupported) => ServiceError::Unsupported,
            Error::Io(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                ServiceError::Unsupported
            }
            error => ServiceError::Failed(error.to_string()),
        }
    }
}
