//! What a prompt asks and what the device can answer with.

/// What the user is asked to verify themselves for.
///
/// A `&str` is a prompt with that reason, letting the user fall back to the
/// device's passcode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prompt {
    pub(crate) reason: String,
    pub(crate) title: Option<String>,
    pub(crate) passcode: bool,
}

impl Prompt {
    /// A prompt giving `reason`, short and in the user's language: "unlock
    /// your notes". Apple shows it as "App is trying to unlock your notes",
    /// Android and Windows below the prompt's title.
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            title: None,
            passcode: true,
        }
    }

    /// The prompt's title where the system shows one (Android), instead of
    /// the app's name.
    #[must_use]
    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Accept only biometrics: the prompt offers no passcode, PIN or
    /// password instead. Windows Hello always offers its PIN, and fprintd
    /// never offers a password, whichever is set.
    #[must_use]
    pub fn biometrics_only(mut self) -> Self {
        self.passcode = false;
        self
    }

    /// The reason given.
    pub fn reason(&self) -> &str {
        &self.reason
    }

    /// Whether the device's passcode is accepted instead of biometrics.
    pub fn accepts_passcode(&self) -> bool {
        self.passcode
    }
}

impl From<&str> for Prompt {
    fn from(reason: &str) -> Self {
        Self::new(reason)
    }
}

impl From<String> for Prompt {
    fn from(reason: String) -> Self {
        Self::new(reason)
    }
}

/// A kind of biometric sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Biometry {
    /// Touch ID, a fingerprint sensor.
    Fingerprint,
    /// Face ID, face unlock, Windows Hello's camera.
    Face,
    /// Optic ID, an iris scanner.
    Iris,
}

/// Whether biometrics can verify the user now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum BiometricState {
    /// Enrolled and ready.
    Ready,
    /// There is a sensor, but the user enrolled nothing on it.
    NotEnrolled,
    /// Too many failed attempts: the passcode unlocks it again.
    LockedOut,
    /// Turned off for this app by the user or by policy, or (iOS) not
    /// described in the app's Info.plist.
    Disabled,
    /// No sensor, or none the app can reach.
    Unavailable,
}

/// What the device can verify the user with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Availability {
    /// Whether biometrics can verify the user now.
    pub biometrics: BiometricState,
    /// The kinds of sensor the device has, enrolled or not; empty where the
    /// system does not say (Windows Hello without a sensor it lists, the
    /// web).
    pub kinds: Vec<Biometry>,
    /// Whether the device's own passcode, PIN or password can verify the
    /// user instead.
    pub passcode: bool,
}

impl Availability {
    /// Nothing can verify the user.
    pub fn none() -> Self {
        Self {
            biometrics: BiometricState::Unavailable,
            kinds: Vec::new(),
            passcode: false,
        }
    }

    /// Whether [`Authenticator::authenticate`](crate::Authenticator::authenticate)
    /// can verify the user with `prompt`'s choice of methods.
    pub fn can_authenticate(&self, prompt: &Prompt) -> bool {
        self.biometrics == BiometricState::Ready || (prompt.passcode && self.passcode)
    }
}
