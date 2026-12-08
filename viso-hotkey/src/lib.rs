//! Global hotkeys: a key with modifiers the app hears whatever program has
//! the keyboard, such as a launcher's ⇧⌘Space.
//!
//! ```no_run
//! use viso_hotkey::{Hotkey, HotkeyError, Hotkeys, Key};
//!
//! # async fn start() -> Result<(), HotkeyError> {
//! let hotkeys = Hotkeys::new();
//! let mut presses = hotkeys.presses();
//! let show = hotkeys
//!     .register(Hotkey::primary(Key::Space).shift(), "Show the launcher")
//!     .await?;
//! loop {
//!     if presses.next().await == show {
//!         // bring the window forward
//!     }
//! }
//! # }
//! ```
//!
//! [`Hotkeys::register`] answers with the hotkey's id once the system took
//! it, or [`HotkeyError::Taken`] when another program holds it. The future
//! needs no async runtime: any executor awaits it, and code without one
//! polls it with [`Registering::try_take`]. [`Presses`] is a stream read
//! the same ways. A hotkey stays registered until
//! [`Hotkeys::unregister`] or the process ends. [`Hotkeys::mock`] registers
//! with a [`Mock`] a test presses.
//!
//! A [`Hotkey`] names its key where a US layout has it. With the `viso`
//! feature, the chord a `HotkeyEditor` recorded converts to one
//! (`Hotkey::try_from(shortcut)`), as does a view's `KeyChord`; with the
//! `dsl` feature, [`dsl`] is the `viso::hotkey` library `.vs` views import.
//!
//! # Platforms
//!
//! | Platform | How | Conflicts |
//! |---|---|---|
//! | macOS | Carbon's `RegisterEventHotKey`, exclusive; no permission needed | `Taken` |
//! | Windows | `RegisterHotKey` on a thread of the crate's own | `Taken` |
//! | Linux, X11 | a grab of the key on the root window (the `x11` feature) | `Taken` |
//! | Linux, Wayland | the desktop portal's global shortcuts (the `portal` feature): the desktop may ask the user, who may bind another key, or none (`Declined`) | the user's choice |
//! | iOS, Android, Web | unsupported | |
//!
//! A key that types text, held with no modifier but Shift, is no hotkey
//! ([`Hotkey::check`]): it would take that text from every program.

#[cfg(feature = "viso")]
mod convert;
#[cfg(feature = "dsl")]
pub mod dsl;
mod feed;
mod hotkey;
mod hotkeys;
mod mock;
mod os;

#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use feed::{Next, Presses};
pub use hotkey::{Hotkey, HotkeyError, HotkeyId, Key, Modifiers};
pub use hotkeys::{Hotkeys, Registering};
pub use mock::Mock;
