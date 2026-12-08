//! `viso-updater` — self-updates for Viso desktop apps.
//!
//! The app checks the feed `[package.update]` in `Viso.toml` names, takes
//! the package for its machine when the feed offers a newer version,
//! checks it is the one the project signed, and puts it in the place of
//! the installed app: the disk image's `.app` over the bundle on macOS,
//! the archive's files over the program's on Windows and Linux. The app
//! runs on until it is started again.
//!
//! ```ignore
//! let Some(updater) = viso_updater::Updater::from_build() else {
//!     return; // no `[package.update]`
//! };
//! if let Some(update) = updater.check().await? {
//!     show(update.version(), update.notes());
//!     let downloaded = update.download_with(|got, of| progress(got, of)).await?;
//!     downloaded.install().await?.restart();
//! }
//! ```
//!
//! `viso package` signs each desktop package's entry with the project's
//! key (`viso updater keygen` makes one; its secret goes in
//! `VISO_UPDATE_SIGNING_KEY`), and `viso updater feed` merges them into the
//! feed served. The public key and the feed's URL are built into the app,
//! which installs only an entry that verifies against the key, whose
//! download has the size and SHA-256 signed, and whose version is newer
//! than its own.
//!
//! A phone's or the web's app is updated by its store; an MSIX install by
//! Windows. There [`Updater::check`] answers [`UpdateError::Unsupported`],
//! or the install [`UpdateError::NotInstalled`].
//!
//! With the `dsl` feature, the `viso::updater` library gives a `.vs` view
//! the same: see [`dsl`].

mod feed;
mod install;
mod unpack;
mod updater;

#[cfg(feature = "dsl")]
pub mod dsl;

pub use feed::is_newer;
pub use updater::{Downloaded, Installed, Update, UpdateError, Updater};

#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
