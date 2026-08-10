//! What a notification says.

/// A notification the system shows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Notification {
    /// Names the notification: posting another with the same id replaces
    /// it, and [`Notifier::withdraw`](crate::Notifier::withdraw) takes it
    /// away by it.
    pub id: String,
    /// The first line, in bold on most systems.
    pub title: String,
    /// The text under the title.
    pub body: String,
}

impl Notification {
    pub fn new(id: impl Into<String>, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            body: body.into(),
        }
    }
}
