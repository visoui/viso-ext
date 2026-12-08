//! In-app purchases: list what the app sells, buy it, hand each purchase's
//! proof to the app's server, and finish it once granted; restore what the
//! user owns, and read where their subscriptions stand.
//!
//! ```no_run
//! use viso_iap::{Options, Outcome, Store};
//!
//! # async fn buy() -> viso_iap::ServiceResult<()> {
//! let store = Store::new();
//! // At launch: renewals, approvals, purchases made elsewhere.
//! let mut transactions = store.transactions();
//! let products = store.products(&["coins.100", "pro.monthly"]).await?;
//! // Show `products[0].price.display`, then, when the user taps it:
//! if let Outcome::Purchased(transaction) = store.purchase("coins.100", &Options::new()).await? {
//!     // Send `transaction.proof` to the server, which checks it with the
//!     // store and grants the coins; then:
//!     store.consume(&transaction).await?;
//! }
//! let later = transactions.next().await;
//! # Ok(())
//! # }
//! ```
//!
//! Every request returns a [`Reply`], a one-shot future that needs no
//! async runtime: any executor awaits it, and code without one polls it
//! with [`Reply::try_take`]. [`Transactions`] is a stream read the same
//! ways. [`Store::mock`] answers from a [`Mock`]'s catalog, for tests.
//!
//! With the `dsl` feature, [`dsl`] is the `viso::iap` library `.vs` views
//! import: they list products, buy and restore with no Rust of the app's
//! own.
//!
//! # Verification is the server's
//!
//! A purchase is only as good as its [`Proof`]: the app's server checks
//! it with the store (the App Store's signed transaction, Google Play's
//! purchase token) before granting anything, and tracks subscriptions
//! from the stores' server notifications. The crate checks nothing itself
//! beyond what StoreKit tells ([`Proof::AppStore::verified`]); code on the
//! device can be changed by whoever holds it.
//!
//! # Platforms
//!
//! | Platform | Store | Through |
//! |---|---|---|
//! | iOS 15+, macOS 12+, tvOS 15+ | App Store | StoreKit 2 |
//! | Android | Google Play | Play Billing 9 |
//! | Windows, Linux, web, watchOS, visionOS | unsupported | |
//!
//! - **Apple.** StoreKit 2 is a Swift API: the crate's build script
//!   compiles its Swift half (`apple/Store.swift`) with Xcode's `swiftc`
//!   and links it with the Swift runtime the system carries, naming the
//!   system's own libraries, so the app needs no `@rpath`; on macOS that
//!   runtime's concurrency is the system's from macOS 12, where an app
//!   using the crate starts. Products come from App Store Connect for the
//!   app's bundle id; a sandbox account (Settings › Developer on a device)
//!   buys without paying.
//! - **Android.** The crate's Java (under `android/java`) drives Play
//!   Billing, which its `android/maven.txt` declares, so `viso package`
//!   fetches the library and its dependencies into the APK; the library's
//!   manifest adds the `BILLING` permission. Products come from the Play
//!   Console for the app's id, once a build of it is uploaded to a test
//!   track; a license tester buys without paying. Without the Play Store
//!   the store answers unsupported.

mod feed;
mod mock;
mod os;
mod product;
mod store;
mod transaction;
mod wire;

#[cfg(feature = "dsl")]
pub mod dsl;

#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use feed::{Next, Transactions};
pub use mock::{Call, Mock};
pub use product::{Kind, Offer, Period, Phase, Price, Product, Subscription, Unit};
pub use store::Store;
pub use transaction::{Options, Outcome, Proof, State, Status, Transaction};
pub use viso_common::{Reply, ServiceError, ServiceResult};
