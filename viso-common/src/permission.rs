//! Where the user's leave for something the OS guards stands.

/// Where the user's leave for a guarded capability (the camera, the
/// microphone, the location, notifications) stands.
///
/// A crate that needs leave answers it from `permission()`, asking no one,
/// and from `request_permission()`, asking the user while it is undecided.
/// A platform that never asks answers [`Granted`](Self::Granted).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PermissionState {
    /// The app may use it. Leave granted only in part, such as an
    /// approximate location, counts as granted.
    Granted,
    /// The user or the system refused; asking again shows nothing, only
    /// the system's settings change it.
    Denied,
    /// Not decided yet: requesting the permission asks the user.
    Prompt,
}

impl PermissionState {
    /// Whether the app may use the capability now.
    pub fn is_granted(self) -> bool {
        self == Self::Granted
    }
}
