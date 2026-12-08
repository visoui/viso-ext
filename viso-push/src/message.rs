//! A message pushed to the app.

/// One message the app's server pushed to the device.
///
/// The data is the payload's own key-value pairs, as the server sent them;
/// the notification is what the system showed (or shows) for it, if
/// anything. A message the user opened by tapping its notification comes
/// with [`is_opened`](Self::is_opened) set; one whose data has a
/// [`link`](Self::link) also opens the app with that link.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Message {
    data: Vec<(String, String)>,
    title: Option<String>,
    body: Option<String>,
    opened: bool,
}

impl Message {
    /// An empty message, to build one for tests.
    pub fn new() -> Self {
        Self::default()
    }

    /// The message with the data pair `key`, `value` added.
    pub fn with(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.insert(key.into(), value.into());
        self
    }

    /// The message with a notification of `title` and `body`.
    pub fn notification(mut self, title: impl Into<String>, body: impl Into<String>) -> Self {
        self.title = Some(title.into()).filter(|t| !t.is_empty());
        self.body = Some(body.into()).filter(|b| !b.is_empty());
        self
    }

    /// The message as the user opened it from its notification.
    pub fn opened(mut self, opened: bool) -> Self {
        self.opened = opened;
        self
    }

    /// The payload's data, as key-value pairs in the order received.
    pub fn data(&self) -> &[(String, String)] {
        &self.data
    }

    /// The data's value for `key`.
    pub fn get(&self, key: &str) -> Option<&str> {
        self.data
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.as_str())
    }

    /// The notification's title, if the message has one.
    pub fn title(&self) -> Option<&str> {
        self.title.as_deref()
    }

    /// The notification's text, if the message has one.
    pub fn body(&self) -> Option<&str> {
        self.body.as_deref()
    }

    /// The link the message opens: its data's `link`, such as
    /// `myapp://chat/42` or a universal link, when not empty.
    ///
    /// Opening the message's notification opens the app with the link, as
    /// any link of a scheme or host it declares does: it reaches
    /// `Application::on_open_url` (and `on open_url` in `.vs`), on a cold
    /// launch as while the app runs, and the message still comes to
    /// [`Push::messages`](crate::Push::messages) as opened. On the web the
    /// page goes to the link when it is of the app's own origin; one that
    /// differs from the page's URL only in its `#` fragment reaches the
    /// app as a link, any other loads that page.
    pub fn link(&self) -> Option<&str> {
        self.get("link").filter(|link| !link.is_empty())
    }

    /// Whether the message shows the user a notification.
    pub fn has_notification(&self) -> bool {
        self.title.is_some() || self.body.is_some()
    }

    /// Whether the user opened the app by tapping the message's
    /// notification.
    pub fn is_opened(&self) -> bool {
        self.opened
    }

    /// Add a data pair; a key already present keeps its first value.
    pub(crate) fn insert(&mut self, key: String, value: String) {
        if self.get(&key).is_none() {
            self.data.push((key, value));
        }
    }

    #[cfg_attr(
        not(any(
            target_os = "android",
            target_vendor = "apple",
            all(target_arch = "wasm32", target_os = "unknown")
        )),
        allow(dead_code)
    )]
    pub(crate) fn set_title(&mut self, title: Option<String>) {
        self.title = title.filter(|t| !t.is_empty());
    }

    #[cfg_attr(
        not(any(
            target_os = "android",
            target_vendor = "apple",
            all(target_arch = "wasm32", target_os = "unknown")
        )),
        allow(dead_code)
    )]
    pub(crate) fn set_body(&mut self, body: Option<String>) {
        self.body = body.filter(|b| !b.is_empty());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_keeps_its_first_value_per_key() {
        let message = Message::new()
            .with("id", "1")
            .with("kind", "chat")
            .with("id", "2")
            .notification("Ann", "")
            .opened(true);
        assert_eq!(message.get("id"), Some("1"));
        assert_eq!(message.data().len(), 2);
        assert_eq!(message.title(), Some("Ann"));
        assert_eq!(message.body(), None);
        assert!(message.has_notification());
        assert!(message.is_opened());
        assert_eq!(message.link(), None);
        assert_eq!(Message::new().with("link", "").link(), None);
        let linked = Message::new().with("link", "myapp://chat/42");
        assert_eq!(linked.link(), Some("myapp://chat/42"));
    }
}
