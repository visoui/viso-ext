//! A message pushed to the app.

/// One message the app's server pushed to the device.
///
/// The data is the payload's own key-value pairs, as the server sent them;
/// the notification is what the system showed (or shows) for it, if
/// anything. A message the user opened by tapping its notification comes
/// with [`is_opened`](Self::is_opened) set.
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
    }
}
