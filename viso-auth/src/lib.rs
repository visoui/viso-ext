//! Biometric authentication on each platform's own service: ask the device
//! what it can verify its owner with, and show its prompt.
//!
//! ```no_run
//! use viso_auth::{Authenticator, BiometricState, Prompt};
//!
//! # async fn unlock() -> viso_auth::ServiceResult<()> {
//! let auth = Authenticator::new();
//! let available = auth.availability().await?;
//! if available.biometrics == BiometricState::Ready {
//!     // Face ID, Touch ID, a fingerprint…, or the device's passcode.
//!     auth.authenticate("unlock your notes").await?;
//!     // Biometrics alone, for a payment.
//!     auth.authenticate(Prompt::new("confirm the payment").biometrics_only())
//!         .await?;
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Every asynchronous call returns a [`Reply`], a one-shot future that
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Reply::try_take`]. The OS answers from its own thread.
//! [`Authenticator::authenticate`] fails with a [`ServiceError`]:
//! [`Cancelled`] when the user, the app or the system dismissed the prompt,
//! [`Denied`] when the user was not recognised or is locked out,
//! [`Unsupported`] when nothing on the device can verify them as asked,
//! [`Failed`] with the system's reason otherwise.
//! [`Authenticator::availability`] tells which of these to expect.
//!
//! The check runs on the device: a success says the device's owner is
//! present, not who they are to a server. For a server, keep a key in the
//! secure store that only an authenticated user may use.
//!
//! For tests without a sensor, [`Authenticator::mock`] answers from a
//! scripted [`Mock`] instead.
//!
//! # Platforms
//!
//! | Platform | Through | Biometrics | Passcode fallback |
//! |---|---|---|---|
//! | macOS, iOS, visionOS | `LAContext` | Touch ID, Face ID, Optic ID | passcode, Mac password, Apple Watch |
//! | Android 9+ | `android.hardware.biometrics.BiometricPrompt` | fingerprint, face, iris (class 2 or 3) | PIN, pattern, password (Android 10+) |
//! | Windows 10+ | Windows Hello's `UserConsentVerifier` | fingerprint, face | Hello PIN, always offered |
//! | Linux, BSDs | fprintd on the system bus (`desktop` feature) | fingerprint | none |
//! | Web | WebAuthn's platform authenticator | whatever it uses | whatever it uses |
//!
//! - **iOS and visionOS.** Face ID and Optic ID need
//!   `NSFaceIDUsageDescription` in the app's Info.plist, the reason shown
//!   the first time the app asks; without it [`Authenticator::availability`]
//!   reports [`BiometricState::Disabled`] and a biometrics-only prompt
//!   fails with [`Failed`] naming the key.
//! - **macOS.** The prompt names the process: the bundle's name in an app,
//!   the executable's otherwise.
//! - **Android.** The crate carries its own Java, loaded from memory under
//!   the app's class loader; the VM and the Activity Viso's Android backend
//!   shows come through `viso-android-env`, and without them every call
//!   answers [`Unsupported`]. The manifest declares
//!   `android.permission.USE_BIOMETRIC` (granted at install): the crate's
//!   `android/manifest.xml` does, which Viso's packager merges in. The title is
//!   [`Prompt::title`], or the app's name; the reason shows beneath it.
//!   Android 9 offers no passcode fallback.
//! - **Windows.** The prompt is Windows Hello's, over the app's window; it
//!   offers the Hello PIN whatever the prompt asks, and a PC without Hello
//!   set up answers [`Unsupported`].
//! - **Linux and the BSDs.** fprintd shows no dialog: the app shows its
//!   own while the reply is pending ("touch the fingerprint reader"), and
//!   the reason is not shown. A finger that does not match answers
//!   [`Denied`]. There is no password fallback.
//! - **Web.** The page needs a secure context, and the prompt transient
//!   user activation in Safari: authenticate from a click or key handler.
//!   The first authentication creates a passkey for the page on the
//!   device's platform authenticator (the browser asks to save it); later
//!   ones ask for it with user verification required. The reason is not
//!   shown, and the browser does not tell the kind of sensor.
//!
//! [`Unsupported`]: ServiceError::Unsupported
//! [`Denied`]: ServiceError::Denied
//! [`Cancelled`]: ServiceError::Cancelled
//! [`Failed`]: ServiceError::Failed

mod authenticator;
mod mock;
mod os;
mod prompt;

pub use authenticator::Authenticator;
pub use mock::{Call, Mock};
pub use prompt::{Availability, BiometricState, Biometry, Prompt};
pub use viso_common::{Reply, ServiceError, ServiceResult};
