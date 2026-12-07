//! What the user did with a notification.

/// What the user did with one of the app's notifications, named by its id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Response {
    /// The user opened the notification itself (clicked or tapped it),
    /// not one of its actions.
    Opened { id: String },
    /// The user chose the notification's action `action`.
    Action { id: String, action: String },
    /// The notification went without the user opening it: dismissed, or
    /// expired, where the system tells.
    Dismissed { id: String },
}

impl Response {
    /// The id of the notification responded to.
    pub fn id(&self) -> &str {
        match self {
            Response::Opened { id } | Response::Action { id, .. } | Response::Dismissed { id } => {
                id
            }
        }
    }
}
