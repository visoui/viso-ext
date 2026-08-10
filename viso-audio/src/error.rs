pub type Result<T> = std::result::Result<T, Error>;

/// Why a device could not be listed, opened or kept.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The platform has no such device, or none in that direction.
    NoDevice,
    /// The stream's device went: unplugged, or taken by the system.
    DeviceLost,
    /// The user did not let the app capture sound.
    Denied,
    /// The platform keeps the sound for something else, as a call.
    Interrupted,
    /// The platform's audio API failed, as it says.
    Platform(String),
    /// The bytes are not a sound that can be read here, as it says.
    Format(String),
    /// A recording's file could not be written, as it says.
    File(String),
    /// This platform has no audio here.
    Unsupported,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NoDevice => f.write_str("no such audio device"),
            Error::DeviceLost => f.write_str("the audio device went"),
            Error::Denied => f.write_str("the user did not let the app capture sound"),
            Error::Interrupted => f.write_str("the sound is taken for something else"),
            Error::Platform(said) => write!(f, "the audio API failed: {said}"),
            Error::Format(said) => write!(f, "the sound could not be read: {said}"),
            Error::File(said) => write!(f, "the recording could not be written: {said}"),
            Error::Unsupported => f.write_str("audio is not supported here"),
        }
    }
}

impl std::error::Error for Error {}
