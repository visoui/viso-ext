# viso-auth

[![crates.io](https://img.shields.io/crates/v/viso-auth.svg)](https://crates.io/crates/viso-auth)
[![docs.rs](https://docs.rs/viso-auth/badge.svg)](https://docs.rs/viso-auth)
[![license](https://img.shields.io/crates/l/viso-auth.svg)](#license)

Biometric authentication for Viso apps, on each platform's own service:
ask what the device can verify its owner with, and show its prompt.

```rust
use viso_auth::{Authenticator, Prompt};

let auth = Authenticator::new();
let available = auth.availability().await?;
// Biometrics, or the device's passcode.
auth.authenticate("unlock your notes").await?;
// Biometrics alone.
auth.authenticate(Prompt::new("confirm the payment").biometrics_only()).await?;
```

A prompt answers `Ok(())` once the user is verified, `Cancelled` when the
user, the app ([`Authenticator::cancel`]) or the system dismissed it,
`Denied` when the user was not recognised or is locked out, and
`Unsupported` when nothing on the device can verify them as asked.
`Authenticator::mock` answers from a script, for tests.

| Platform | Through | Notes |
|---|---|---|
| macOS, iOS, visionOS | `LAContext` | Touch ID, Face ID, Optic ID; passcode, password or Apple Watch as fallback |
| Android 9+ | `android.hardware.biometrics.BiometricPrompt` | class 2 or 3 biometrics; PIN, pattern or password from Android 10 |
| Windows 10+ | Windows Hello (`UserConsentVerifier`) | Hello's PIN is always offered |
| Linux, BSDs | fprintd (`desktop` feature) | no dialog: the app shows its own; no password fallback |
| Web | WebAuthn platform authenticator | secure context; the first prompt saves a passkey for the page |

## What the app declares

Linking the crate declares what it needs on Android: its `android/manifest.xml`
asks for `USE_BIOMETRIC`, which Viso's packager merges into the app's manifest.
The app gives only the reason Face ID shows:

```toml
# Viso.toml
[package.permissions]
biometrics = "Unlocks your notes"
```

- **iOS, visionOS**: that reason is `NSFaceIDUsageDescription` in Info.plist,
  shown the first time Face ID or Optic ID is used. Without it the
  availability reports `Disabled` and a biometrics-only prompt fails.
- **Android**: `android.permission.USE_BIOMETRIC`, from the crate's
  fragment. The crate's Java is embedded and loaded from memory; the
  activity is the one Viso shows, through `viso-android-env`.
- **Linux**: fprintd installed, with a reader; the default polkit rules let
  the active session's user verify.

## Installation

```toml
[dependencies]
viso-auth = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
