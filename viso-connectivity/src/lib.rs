//! Multi-platform abstractions for querying the device's active network
//! connection types and reacting to connectivity changes.
//!
//! All types & functions in this crate are platform-independent, so your app
//! code doesn't need to know which backend is in use. Here's how each platform
//! is implemented, in case you're curious:
//!
//! * **Android**: reads `ConnectivityManager` / `NetworkCapabilities` over JNI
//!   and observes changes via `registerDefaultNetworkCallback`.
//!   **Minimum API level: 26 (Android 8.0)**.
//! * **iOS / macOS**: reads and observes the default path through
//!   `Network.framework`'s `nw_path_monitor`.
//! * **Linux**: talks to NetworkManager over D-Bus (`org.freedesktop.NetworkManager`)
//!   and observes its `StateChanged` signal.
//! * **Windows**: reads WinRT `NetworkInformation` connection profiles and
//!   observes the `NetworkStatusChanged` event.
//! * **Web**: `navigator.onLine`, the link type from the Network Information
//!   API where the browser has it (else [`ConnectivityType::Other`] while
//!   online), and the `online` / `offline` / connection `change` events.
//!   The callback runs on the page's thread.
//!
//! ## Return-value semantics
//!
//! [`Connectivity::check`] returns every currently-active connection type. The
//! returned list is never empty; when the device is fully offline it contains
//! exactly `[ConnectivityType::None]`. This mirrors Flutter's `connectivity_plus`.
//!
//! ## Callbacks and thread contexts
//!
//! The callback passed to [`Connectivity::watch`] runs on a background thread or
//! the platform's notification queue. Dropping the returned [`Subscription`]
//! cancels the watch.

mod error;
mod os;

pub use error::{Error, Result};

/// A single active network connection type.
///
/// Mirrors Flutter's `connectivity_plus` `ConnectivityResult`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectivityType {
    /// Bluetooth PAN / tethering.
    Bluetooth,
    /// Wi-Fi.
    Wifi,
    /// Wired ethernet.
    Ethernet,
    /// Cellular / mobile data.
    Mobile,
    /// A VPN interface.
    Vpn,
    /// A satellite connection.
    Satellite,
    /// Some other connection type the platform couldn't classify.
    Other,
    /// No connectivity. Appears alone; never alongside another variant.
    None,
}

/// The callback invoked on every connectivity change.
pub(crate) type WatchCallback = Box<dyn FnMut(Vec<ConnectivityType>) + Send + 'static>;

/// A platform-independent handle for querying connectivity.
///
/// This is a zero-sized handle; construct one with [`Connectivity::new`] and
/// call its methods. Nothing is cached, so every call reads a fresh value.
#[derive(Clone, Copy, Debug, Default)]
pub struct Connectivity;

impl Connectivity {
    /// Creates a new connectivity handle.
    pub fn new() -> Self {
        Self
    }

    /// Returns every currently-active [`ConnectivityType`].
    ///
    /// The returned list is never empty; when fully offline it is
    /// `vec![ConnectivityType::None]`.
    pub fn check(&self) -> Result<Vec<ConnectivityType>> {
        os::check()
    }

    /// Subscribes to connectivity changes.
    ///
    /// The callback runs on a background thread / platform queue and may be
    /// invoked many times. The returned [`Subscription`] cancels the watch when
    /// dropped, so you must keep it alive for as long as you want updates.
    pub fn watch<F>(&self, on_change: F) -> Result<Subscription>
    where
        F: FnMut(Vec<ConnectivityType>) + Send + 'static,
    {
        os::watch(Box::new(on_change))
    }
}

/// An active connectivity subscription created by [`Connectivity::watch`].
///
/// Dropping this handle immediately cancels the subscription.
#[must_use = "dropping the Subscription immediately cancels the connectivity watch"]
pub struct Subscription {
    /// Platform-specific teardown, run exactly once on drop.
    cancel: Option<Box<dyn FnOnce() + Send + 'static>>,
}

impl Subscription {
    /// Wraps a platform-specific cancel closure into a `Subscription`.
    pub(crate) fn new(cancel: impl FnOnce() + Send + 'static) -> Self {
        Self {
            cancel: Some(Box::new(cancel)),
        }
    }

    /// A subscription that does nothing on drop.
    ///
    /// Used by platforms that can't push change events.
    #[allow(dead_code)]
    pub(crate) fn noop() -> Self {
        Self { cancel: None }
    }

    /// Cancels the subscription now, rather than waiting until drop.
    pub fn cancel(mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

impl std::fmt::Debug for Subscription {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Subscription")
            .field("active", &self.cancel.is_some())
            .finish()
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connectivity_type_eq_and_debug() {
        assert_eq!(ConnectivityType::Wifi, ConnectivityType::Wifi);
        assert_ne!(ConnectivityType::Wifi, ConnectivityType::None);
        assert_eq!(format!("{:?}", ConnectivityType::Mobile), "Mobile");
    }

    #[test]
    fn noop_subscription_is_inactive() {
        let sub = Subscription::noop();
        assert!(format!("{sub:?}").contains("active: false"));
    }

    #[test]
    fn cancel_runs_closure_once() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let count = Arc::new(AtomicUsize::new(0));
        let c = count.clone();
        let sub = Subscription::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        });
        sub.cancel();
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }
}
