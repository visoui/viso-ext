//! Error and result types for the crate.

use std::fmt;

/// The result type used throughout this crate.
pub type Result<T> = std::result::Result<T, Error>;

/// Something went wrong while talking to the platform's sensor APIs.
#[non_exhaustive]
pub enum Error {
    /// This platform gives apps no reading of the sensor asked for.
    Unsupported,

    /// The requested sensor is not present on this device.
    ///
    /// The string names the sensor (e.g. `"Barometer"`).
    SensorUnavailable(String),

    /// The Android environment (JVM / current activity) could not be reached.
    ///
    /// This usually means the crate was used outside of an Android app context,
    /// or before the activity was available.
    AndroidEnvironment,

    /// A call into the Android platform (via JNI) failed.
    #[cfg(target_os = "android")]
    Java(jni::errors::Error),

    /// The platform reported an error while delivering readings.
    Platform(String),

    /// Something failed in a way we don't have a more specific variant for.
    Unknown,
}

impl Clone for Error {
    fn clone(&self) -> Self {
        match self {
            Error::Unsupported => Error::Unsupported,
            Error::SensorUnavailable(name) => Error::SensorUnavailable(name.clone()),
            Error::AndroidEnvironment => Error::AndroidEnvironment,
            // `jni::errors::Error` is not `Clone`, so preserve its message.
            #[cfg(target_os = "android")]
            Error::Java(err) => Error::Platform(err.to_string()),
            Error::Platform(msg) => Error::Platform(msg.clone()),
            Error::Unknown => Error::Unknown,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unsupported => write!(f, "sensors are not supported on this platform"),
            Error::SensorUnavailable(name) => {
                write!(f, "this device has no {name} sensor")
            }
            Error::AndroidEnvironment => {
                write!(f, "could not access the Android environment")
            }
            #[cfg(target_os = "android")]
            Error::Java(err) => write!(f, "a JNI call failed: {err}"),
            Error::Platform(msg) => write!(f, "the platform reported an error: {msg}"),
            Error::Unknown => write!(f, "an unknown error occurred"),
        }
    }
}

impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Mirror `Display`, but keep the variant name for developer output.
        match self {
            Error::Unsupported => write!(f, "Unsupported"),
            Error::SensorUnavailable(name) => {
                f.debug_tuple("SensorUnavailable").field(name).finish()
            }
            Error::AndroidEnvironment => write!(f, "AndroidEnvironment"),
            #[cfg(target_os = "android")]
            Error::Java(err) => f.debug_tuple("Java").field(err).finish(),
            Error::Platform(msg) => f.debug_tuple("Platform").field(msg).finish(),
            Error::Unknown => write!(f, "Unknown"),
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

#[cfg(target_os = "android")]
impl From<jni::errors::Error> for Error {
    fn from(err: jni::errors::Error) -> Self {
        Error::Java(err)
    }
}

#[cfg(target_os = "windows")]
impl From<windows::core::Error> for Error {
    fn from(err: windows::core::Error) -> Self {
        Error::Platform(err.to_string())
    }
}
