pub type Result<T> = std::result::Result<T, Error>;

/// Errors encountered when talking to the platform's Bluetooth stack.
#[derive(Debug)]
pub enum Error {
    /// Couldn't acquire the Android environment.
    ///
    /// See the `viso-android-env` crate for more details.
    AndroidEnvironment,
    #[cfg(target_os = "android")]
    Java(jni::errors::Error),
    /// Talking to the platform's Bluetooth stack failed (e.g. a WinRT API on
    /// Windows, CoreBluetooth on Apple, or the D-Bus call to BlueZ on Linux).
    Platform(String),
    /// The user (or system) denied permission to use Bluetooth.
    PermissionDenied,
    /// The Bluetooth adapter is powered off (or otherwise unavailable).
    AdapterOff,
    /// The operation needs a live connection, but the device isn't connected.
    NotConnected,
    /// The requested GATT service wasn't found after discovery.
    ServiceNotFound,
    /// The requested GATT characteristic (or descriptor) wasn't found after
    /// discovery.
    CharacteristicNotFound,
    /// A blocking request (connect, read, write, …) timed out.
    Timeout,
    /// This operation isn't available on this platform (e.g. `request_mtu` is
    /// Android-only), or Bluetooth is unsupported here entirely.
    Unsupported,
    /// An unknown error occurred.
    Unknown,
}

impl Clone for Error {
    fn clone(&self) -> Self {
        match self {
            Error::AndroidEnvironment => Error::AndroidEnvironment,
            // `jni::errors::Error` isn't `Clone`, so preserve its message instead.
            #[cfg(target_os = "android")]
            Error::Java(err) => Error::Platform(err.to_string()),
            Error::Platform(msg) => Error::Platform(msg.clone()),
            Error::PermissionDenied => Error::PermissionDenied,
            Error::AdapterOff => Error::AdapterOff,
            Error::NotConnected => Error::NotConnected,
            Error::ServiceNotFound => Error::ServiceNotFound,
            Error::CharacteristicNotFound => Error::CharacteristicNotFound,
            Error::Timeout => Error::Timeout,
            Error::Unsupported => Error::Unsupported,
            Error::Unknown => Error::Unknown,
        }
    }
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

#[cfg(target_os = "linux")]
impl From<zbus::zvariant::Error> for Error {
    fn from(value: zbus::zvariant::Error) -> Self {
        Self::Platform(value.to_string())
    }
}

#[cfg(target_os = "linux")]
impl From<zbus::fdo::Error> for Error {
    fn from(value: zbus::fdo::Error) -> Self {
        Self::Platform(value.to_string())
    }
}

#[cfg(target_os = "windows")]
impl From<windows::core::Error> for Error {
    fn from(value: windows::core::Error) -> Self {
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
            Error::Platform(msg) => write!(f, "platform bluetooth error: {msg}"),
            Error::PermissionDenied => f.write_str("bluetooth permission denied"),
            Error::AdapterOff => f.write_str("the bluetooth adapter is off"),
            Error::NotConnected => f.write_str("the device is not connected"),
            Error::ServiceNotFound => f.write_str("gatt service not found"),
            Error::CharacteristicNotFound => f.write_str("gatt characteristic not found"),
            Error::Timeout => f.write_str("the bluetooth request timed out"),
            Error::Unsupported => f.write_str("this operation is unsupported on this platform"),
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

impl From<Error> for viso_common::ServiceError {
    fn from(error: Error) -> Self {
        use viso_common::ServiceError;
        match error {
            Error::PermissionDenied => ServiceError::Denied,
            Error::AdapterOff => ServiceError::Disabled,
            Error::Timeout => ServiceError::TimedOut,
            Error::Unsupported => ServiceError::Unsupported,
            other => ServiceError::Failed(other.to_string()),
        }
    }
}
