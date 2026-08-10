# viso-secure-storage

[![crates.io](https://img.shields.io/crates/v/viso-secure-storage.svg)](https://crates.io/crates/viso-secure-storage)
[![docs.rs](https://docs.rs/viso-secure-storage/badge.svg)](https://docs.rs/viso-secure-storage)
[![license](https://img.shields.io/crates/l/viso-secure-storage.svg)](#license)

Small secrets (tokens, passwords, keys) in each OS's credential store, scoped
to the app.

```rust
use viso_secure_storage::{SecureStorage, ServiceResult};

async fn remember() -> ServiceResult<()> {
    let storage = SecureStorage::new("com.example.app");
    storage.set("token", b"s3cr3t").await?;
    assert_eq!(storage.get("token").await?, Some(b"s3cr3t".to_vec()));
    storage.remove("token").await // removing a missing key succeeds too
}
```

Every call returns a `viso_common::Reply`, a one-shot future that needs no
async runtime: await it on any executor, or take it with `try_take` once it
has answered. Failures are `ServiceError::{Unsupported, Denied, Cancelled,
Failed}`.

`SecureStorage::in_memory(app_id)` keeps the secrets in memory instead, for
tests and for code that runs without an OS store.

## Platform behavior

| OS | Store | An entry |
|----|-------|----------|
| macOS, iOS | the Keychain | a generic password: service the app id, account the key |
| Windows | the Credential Manager | a generic credential targeted `app-id/key`, persisted on this machine |
| Linux, the BSDs | the Secret Service (GNOME Keyring, KWallet, KeePassXC) | an item in the default collection with attributes `service` (the app id) and `account` (the key) |
| Android | the Android keystore | the value sealed by an AES-GCM key the keystore holds, kept in the app's private preferences |
| Web | none | every call answers `Unsupported` |

- macOS writes to the login keychain: the data protection keychain needs a
  keychain-access-group entitlement, which an unsigned binary lacks. The
  Keychain and the Credential Manager answer at once.
- A Windows credential holds at most 2560 bytes.
- The Secret Service is reached over the session bus, behind the `desktop`
  feature (on by default). A locked collection is unlocked through the
  service's prompt; dismissing it answers `Cancelled`. Without a session bus
  or a Secret Service, or with `desktop` off, calls answer `Unsupported`.
- On Android the crate carries its own Java, compiled into a dex at build
  time and loaded through `InMemoryDexClassLoader`, so the **minimum Android
  API level is 26**. The VM and the Application context come from the UI
  framework through `viso-android-env`. A value sealed by a keystore key the device no
  longer holds (a backup restored onto another device) reads as missing.
  Building for Android needs the Android SDK and a JDK (`ANDROID_HOME`,
  `JAVA_HOME`).
- A web page has nowhere to keep a secret its own scripts and extensions
  cannot read, so the web build reports `Unsupported` rather than pretend.

## Testing

`cargo test -p viso-secure-storage -- --ignored` runs a round trip through
the real OS store with a throwaway app id and removes the entry afterwards.

## Installation

```toml
[dependencies]
viso-secure-storage = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
