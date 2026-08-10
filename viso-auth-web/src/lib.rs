//! OS-managed web authentication sessions.
//!
//! This crate wraps native APIs for OAuth and SSO flows. It presents a
//! system-managed browser view and routes the authentication redirect back to
//! your app without requiring a local HTTP server.
//!
//! # Platform support
//!
//! - **iOS** — backed by [`ASWebAuthenticationSession`].
//!
//! Other platforms currently return [`Error::Unsupported`].
//!
//! [`ASWebAuthenticationSession`]: https://developer.apple.com/documentation/authenticationservices/aswebauthenticationsession

#![allow(clippy::result_unit_err)]

mod error;
mod os;

pub use error::{Error, Result};

/// Configures and starts a web authentication session.
pub struct AuthSession<'a> {
    url: &'a str,
    callback_scheme: &'a str,
    prefers_ephemeral: bool,
}

impl<'a> AuthSession<'a> {
    /// Build a session for `url`, expecting the IdP to redirect back to a
    /// `<callback_scheme>://...` URL (no `://` in the scheme arg).
    pub fn new(url: &'a str, callback_scheme: &'a str) -> Self {
        Self {
            url,
            callback_scheme,
            prefers_ephemeral: false,
        }
    }

    /// Don't share cookies with Safari. Off by default, so users can take
    /// advantage of an existing Google/etc. login on the device.
    pub fn prefers_ephemeral_web_browser_session(mut self, prefers_ephemeral: bool) -> Self {
        self.prefers_ephemeral = prefers_ephemeral;
        self
    }

    /// Start the auth session. Must be called from the main UI thread.
    ///
    /// `on_completion` fires once on main with either the callback URL or an
    /// [`Error`]. The returned handle lets you cancel.
    pub fn start<F>(self, on_completion: F) -> Result<AuthSessionHandle>
    where
        F: FnOnce(Result<String>) + Send + 'static,
    {
        if self.url.is_empty() {
            return Err(Error::MalformedUri);
        }
        if self.callback_scheme.is_empty() {
            return Err(Error::MalformedUri);
        }
        os::start(
            self.url,
            self.callback_scheme,
            self.prefers_ephemeral,
            on_completion,
        )
        .map(|inner| AuthSessionHandle { inner })
    }
}

/// A handle to an active authentication session returned by [AuthSession::start].
#[derive(Clone)]
pub struct AuthSessionHandle {
    inner: os::Handle,
}

impl AuthSessionHandle {
    /// Cancel the authentication session. The completion callback fires with [`Error::UserCancelled`].
    /// No-op if the session has already finished. Safe to call from any thread.
    pub fn cancel(&self) {
        self.inner.cancel();
    }
}
