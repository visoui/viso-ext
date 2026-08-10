//! Small secrets (tokens, passwords, keys) in each OS's credential store,
//! scoped to the app.
//!
//! ```no_run
//! use viso_secure_storage::SecureStorage;
//!
//! # async fn demo() -> viso_secure_storage::ServiceResult<()> {
//! let storage = SecureStorage::new("com.example.app");
//! storage.set("token", b"s3cr3t").await?;
//! assert_eq!(storage.get("token").await?, Some(b"s3cr3t".to_vec()));
//! storage.remove("token").await?;
//! # Ok(())
//! # }
//! ```
//!
//! Every call returns a [`Reply`], a one-shot future that needs no async
//! runtime: await it, or take it with [`Reply::try_take`] once it has
//! answered. The stores:
//!
//! | OS | Store | An entry |
//! |----|-------|----------|
//! | macOS, iOS | the Keychain | a generic password, service the app id, account the key |
//! | Windows | the Credential Manager | a generic credential targeted `app-id/key` |
//! | Linux, the BSDs | the Secret Service (GNOME Keyring, KWallet, KeePassXC) | an item in the default collection, attributes `service` (the app id) and `account` (the key) |
//! | Android | the Android keystore | the value sealed by an AES-GCM key the keystore holds, kept in the app's private preferences |
//! | Web | none | every call answers [`ServiceError::Unsupported`] |
//!
//! On macOS and iOS and on Windows a call answers at once; on Linux and
//! Android it answers from a worker thread, in the order the calls were
//! made. On Linux a locked collection is unlocked through the service's
//! prompt, which answers [`ServiceError::Cancelled`] when the user
//! dismisses it; without a session bus or a Secret Service, or with the
//! `desktop` feature off, calls answer [`ServiceError::Unsupported`].
//!
//! Values are meant to be small: a Windows credential holds at most 2560
//! bytes.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

pub use viso_common::{Reply, ServiceError, ServiceResult};

#[cfg(target_os = "android")]
mod android;
#[cfg(target_os = "windows")]
mod credentials;
#[cfg(target_vendor = "apple")]
mod keychain;
#[cfg(all(
    feature = "desktop",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
mod secret_service;

/// One kind of store behind [`SecureStorage`].
trait Store: Send + Sync {
    fn get(&self, key: &str) -> Reply<Option<Vec<u8>>>;
    fn set(&self, key: &str, value: &[u8]) -> Reply<()>;
    fn remove(&self, key: &str) -> Reply<()>;
}

/// Secrets in the OS credential store, under one app id.
///
/// The app id (a reverse-DNS name such as `com.example.app` reads best)
/// keeps this app's entries apart from every other app's in stores the
/// user's apps share, and apart from other ids in the same app. Clones
/// share one store.
#[derive(Clone)]
pub struct SecureStorage {
    app_id: Arc<str>,
    store: Arc<dyn Store>,
}

impl SecureStorage {
    /// The OS credential store, scoped to `app_id`.
    pub fn new(app_id: &str) -> Self {
        Self {
            app_id: app_id.into(),
            store: system(app_id),
        }
    }

    /// A store that keeps its secrets in memory for as long as it (or a
    /// clone) lives, answering every call at once: for tests, and for code
    /// that runs without an OS store.
    pub fn in_memory(app_id: &str) -> Self {
        Self {
            app_id: app_id.into(),
            store: Arc::new(Memory::default()),
        }
    }

    /// The app id the entries are scoped to.
    pub fn app_id(&self) -> &str {
        &self.app_id
    }

    /// The value stored under `key`, or `None`.
    pub fn get(&self, key: &str) -> Reply<Option<Vec<u8>>> {
        self.store.get(key)
    }

    /// Store `value` under `key`, replacing any previous value.
    pub fn set(&self, key: &str, value: &[u8]) -> Reply<()> {
        self.store.set(key, value)
    }

    /// Delete `key`; deleting a missing key succeeds.
    pub fn remove(&self, key: &str) -> Reply<()> {
        self.store.remove(key)
    }
}

impl fmt::Debug for SecureStorage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecureStorage")
            .field("app_id", &self.app_id)
            .finish_non_exhaustive()
    }
}

#[cfg(target_vendor = "apple")]
fn system(app_id: &str) -> Arc<dyn Store> {
    Arc::new(keychain::Keychain::new(app_id))
}

#[cfg(target_os = "windows")]
fn system(app_id: &str) -> Arc<dyn Store> {
    Arc::new(credentials::Credentials::new(app_id))
}

#[cfg(all(
    feature = "desktop",
    any(
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )
))]
fn system(app_id: &str) -> Arc<dyn Store> {
    Arc::new(secret_service::SecretService::new(app_id))
}

#[cfg(target_os = "android")]
fn system(app_id: &str) -> Arc<dyn Store> {
    Arc::new(android::Keystore::new(app_id))
}

#[cfg(not(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "android",
    all(
        feature = "desktop",
        any(
            target_os = "linux",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        )
    )
)))]
fn system(_app_id: &str) -> Arc<dyn Store> {
    /// No store: the Web (a page has nowhere to keep a secret its scripts,
    /// extensions and the user's other tabs on the origin cannot read), a
    /// desktop build without its session bus, any other OS.
    struct Unsupported;

    impl Store for Unsupported {
        fn get(&self, _key: &str) -> Reply<Option<Vec<u8>>> {
            Reply::err(ServiceError::Unsupported)
        }

        fn set(&self, _key: &str, _value: &[u8]) -> Reply<()> {
            Reply::err(ServiceError::Unsupported)
        }

        fn remove(&self, _key: &str) -> Reply<()> {
            Reply::err(ServiceError::Unsupported)
        }
    }

    Arc::new(Unsupported)
}

/// Secrets in a map.
#[derive(Default)]
struct Memory(Mutex<HashMap<String, Vec<u8>>>);

impl Memory {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<u8>>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Store for Memory {
    fn get(&self, key: &str) -> Reply<Option<Vec<u8>>> {
        Reply::ready(Ok(self.map().get(key).cloned()))
    }

    fn set(&self, key: &str, value: &[u8]) -> Reply<()> {
        self.map().insert(key.to_owned(), value.to_vec());
        Reply::ready(Ok(()))
    }

    fn remove(&self, key: &str) -> Reply<()> {
        self.map().remove(key);
        Reply::ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now<T>(mut reply: Reply<T>) -> ServiceResult<T> {
        reply.try_take().expect("memory answers at once")
    }

    #[test]
    fn a_secret_round_trips_through_memory() {
        let storage = SecureStorage::in_memory("dev.viso.secure-storage-test");
        assert_eq!(storage.app_id(), "dev.viso.secure-storage-test");
        assert_eq!(now(storage.get("token")), Ok(None));
        assert_eq!(now(storage.set("token", b"first")), Ok(()));
        assert_eq!(now(storage.set("token", b"second")), Ok(()));
        let clone = storage.clone();
        assert_eq!(now(clone.get("token")), Ok(Some(b"second".to_vec())));
        assert_eq!(now(storage.remove("token")), Ok(()));
        assert_eq!(now(storage.remove("token")), Ok(()));
        assert_eq!(now(clone.get("token")), Ok(None));
    }

    #[test]
    fn the_store_is_shared_across_threads() {
        fn send_sync<T: Send + Sync>() {}
        send_sync::<SecureStorage>();
    }
}
