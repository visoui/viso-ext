//! How the app's calls are shown by the system.

/// How the app's calls are shown: the name the system gives them, whether
/// they may be video calls, whether they go in the system's call log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Config {
    pub(crate) name: String,
    pub(crate) video: bool,
    pub(crate) recents: bool,
    pub(crate) ringtone: Option<String>,
    pub(crate) icon: Option<Vec<u8>>,
}

impl Config {
    /// Calls shown under `name`, the app's: video calls allowed, kept in
    /// the system's call log.
    pub fn new(name: impl Into<String>) -> Config {
        Config {
            name: name.into(),
            video: true,
            recents: true,
            ringtone: None,
            icon: None,
        }
    }

    /// Whether calls may be video calls.
    pub fn video(mut self, video: bool) -> Config {
        self.video = video;
        self
    }

    /// Whether calls go in the system's call log (iOS's Recents, Android's
    /// call log), where the user calls back from.
    pub fn recents(mut self, recents: bool) -> Config {
        self.recents = recents;
        self
    }

    /// The sound a call rings with: a file in the app's bundle (iOS) or
    /// its raw resources (Android), by name; the system's ringtone unless
    /// set, or where the app carries no such file.
    pub fn ringtone(mut self, file: impl Into<String>) -> Config {
        self.ringtone = Some(file.into());
        self
    }

    /// The icon the system's call screen shows for the app: a PNG, a
    /// 40-point square template (its alpha alone counts) on iOS.
    pub fn icon(mut self, png: impl Into<Vec<u8>>) -> Config {
        self.icon = Some(png.into());
        self
    }
}
