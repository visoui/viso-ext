//! What a notification says, and what the user may do with it.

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
    /// The buttons it shows, in order, where the system shows buttons; the
    /// one the user chooses comes back as a
    /// [`Response::Action`](crate::Response::Action).
    pub actions: Vec<Action>,
    /// Whether it needs the user now, as a call ringing does; see
    /// [`Notification::urgent`].
    pub urgent: bool,
}

/// A button on a notification.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Action {
    /// What the response names the action by.
    pub id: String,
    /// The button's text.
    pub title: String,
    /// Whether choosing it brings the app forward, as opening the
    /// notification does. Otherwise the app hears of it where it is, in
    /// the background too. Only Apple's systems tell the two apart.
    pub foreground: bool,
}

impl Notification {
    pub fn new(id: impl Into<String>, title: impl Into<String>, body: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
            urgent: false,
        }
    }

    /// Adds a button reading `title` after those added before; choosing it
    /// answers [`Response::Action`](crate::Response::Action) with `id`,
    /// leaving the app where it is.
    pub fn action(mut self, id: impl Into<String>, title: impl Into<String>) -> Self {
        self.actions.push(Action {
            id: id.into(),
            title: title.into(),
            foreground: false,
        });
        self
    }

    /// Adds a button that brings the app forward as it is chosen, as
    /// opening the notification does: one answering a call, say.
    pub fn foreground_action(mut self, id: impl Into<String>, title: impl Into<String>) -> Self {
        self.actions.push(Action {
            id: id.into(),
            title: title.into(),
            foreground: true,
        });
        self
    }

    /// Marks the notification as needing the user now, as a call ringing
    /// does, or not: time-sensitive on Apple's systems (breaking through a
    /// Focus where the app has the entitlement), with the system's sound;
    /// critical on Linux, which shows it through do-not-disturb and keeps
    /// it up until the user acts; kept up until the user acts on the web.
    /// Windows and Android show it as any other.
    pub fn urgent(mut self, urgent: bool) -> Self {
        self.urgent = urgent;
        self
    }
}
