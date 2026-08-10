pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    /// The authorization URL is invalid.
    MalformedUri,

    /// The session was not started on the main UI thread.
    NotMainThread,

    /// The authentication session was cancelled by the user.
    UserCancelled,
    /// The operating system reported an authentication error.
    ///
    /// On iOS, this corresponds to an `ASWebAuthenticationSessionError`
    /// other than `canceledLogin`.
    AuthFailed(String),
    /// This platform is not currently supported by `viso-auth-web`.
    Unsupported,
    /// An unknown error occurred.
    Unknown,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::MalformedUri => f.write_str("malformed authorization URL"),
            Error::NotMainThread => f.write_str("must be called from the main UI thread"),
            Error::UserCancelled => f.write_str("user cancelled the authentication session"),
            Error::AuthFailed(msg) => write!(f, "authentication failed: {msg}"),
            Error::Unsupported => {
                f.write_str("web authentication sessions are not supported on this platform")
            }
            Error::Unknown => f.write_str("unknown error"),
        }
    }
}

impl std::error::Error for Error {}
