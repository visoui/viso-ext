//! What registering needs to know about the app's push setup.

/// The app's push setup, for the platforms whose push service needs one:
/// the Firebase project on Android, the server's VAPID key on the web.
/// Apple's APNs needs nothing here (the app's entitlement names it).
///
/// ```
/// use viso_push::{Config, Firebase};
///
/// let config = Config::new()
///     .firebase(Firebase {
///         project_id: "notes-1234".into(),
///         app_id: "1:123456789012:android:0123456789abcdef".into(),
///         api_key: "AIza…".into(),
///         sender_id: "123456789012".into(),
///     })
///     .vapid_key("BN4GvZtEZiZuqFJiLNpT1Bc…");
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Config {
    pub(crate) firebase: Option<Firebase>,
    pub(crate) vapid_key: Option<String>,
}

/// The Firebase project an Android app receives FCM messages through: the
/// values of its `google-services.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Firebase {
    /// `project_info.project_id`.
    pub project_id: String,
    /// `client[].client_info.mobilesdk_app_id`: `1:<number>:android:<hex>`.
    pub app_id: String,
    /// `client[].api_key[].current_key`.
    pub api_key: String,
    /// `project_info.project_number`, the sender messages come from.
    pub sender_id: String,
}

impl Config {
    pub fn new() -> Self {
        Self::default()
    }

    /// Receive FCM messages on Android through `firebase`.
    pub fn firebase(mut self, firebase: Firebase) -> Self {
        self.firebase = Some(firebase);
        self
    }

    /// Subscribe on the web with the server's VAPID public key: the
    /// base64url text of its uncompressed P-256 point.
    pub fn vapid_key(mut self, key: impl Into<String>) -> Self {
        self.vapid_key = Some(key.into());
        self
    }

    /// The Firebase project, if one is set.
    pub fn firebase_project(&self) -> Option<&Firebase> {
        self.firebase.as_ref()
    }

    /// The VAPID public key, if one is set.
    pub fn vapid_public_key(&self) -> Option<&str> {
        self.vapid_key.as_deref()
    }
}
