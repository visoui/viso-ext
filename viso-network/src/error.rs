pub type Result<T> = std::result::Result<T, Error>;

/// Errors encountered when reading Wi-Fi network information.
#[derive(Debug)]
pub enum Error {
    /// Couldn't acquire the Android environment.
    ///
    /// See the `viso-android-env` crate for more details.
    AndroidEnvironment,
    #[cfg(target_os = "android")]
    Java(jni::errors::Error),
    /// Talking to the platform's networking service failed
    /// (e.g. the D-Bus call to NetworkManager on Linux, or a Win32 API on
    /// Windows).
    Platform(String),
    /// This platform is unsupported.
    Unsupported,
    /// An unknown error occurred.
    Unknown,
}

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for Error {
    fn from(value: jni::errors::Error) -> Self {
        Self::Java(value)
    }
}

#[cfg(target_os = "linux")]
impl From<zbus::Error> for Error {
    fn from(value: zbus::Error) -> Self {
        Self::Platform(value.to_string())
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::AndroidEnvironment => {
                f.write_str("couldn't access the Android/Java environment")
            }
            #[cfg(target_os = "android")]
            Error::Java(err) => write!(f, "Java error: {err}"),
            Error::Platform(msg) => write!(f, "platform network error: {msg}"),
            Error::Unsupported => f.write_str("this platform is unsupported"),
            Error::Unknown => f.write_str("unknown error"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(target_os = "android")]
            Error::Java(err) => Some(err),
            _ => None,
        }
    }
}
