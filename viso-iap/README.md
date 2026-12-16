# viso-iap

[![crates.io](https://img.shields.io/crates/v/viso-iap.svg)](https://crates.io/crates/viso-iap)
[![docs.rs](https://docs.rs/viso-iap/badge.svg)](https://docs.rs/viso-iap)
[![license](https://img.shields.io/crates/l/viso-iap.svg)](#license)

In-app purchases for Viso apps: list what the app sells, buy it, hand each
purchase's proof to the app's server, and finish it once granted; restore
what the user owns, and read where their subscriptions stand. The App Store
through StoreKit 2, Google Play through Play Billing.

```rust
use viso_iap::{Options, Outcome, Store};

// As the app starts: renewals, approvals, purchases made elsewhere.
let store = Store::new();
let mut transactions = store.transactions();

let products = store.products(&["coins.100", "pro.monthly"]).await?;
println!("{} {}", products[0].title, products[0].price.display);

match store.purchase("coins.100", &Options::new()).await? {
    Outcome::Purchased(transaction) => {
        // Send `transaction.proof` to the server, which checks it with the
        // store and grants the coins; then:
        store.consume(&transaction).await?;
    }
    Outcome::Pending => {
        // Ask to Buy, or a payment that takes time: it comes on the stream.
    }
}

let owned = store.restore().await?; // a "Restore purchases" button
let statuses = store.subscriptions(&["pro.monthly"]).await?;
```

Every request answers a `Reply`, which any executor awaits and code
without one polls with `try_take`; `Transactions` is a stream read the same
ways. `Store::mock` answers from a `Mock`'s catalog, for tests.

A transaction is finished once the app has granted it: `finish` for what
the user keeps (a non-consumable, a subscription), `consume` for what is
used up and bought again. Google Play refunds a purchase left unfinished
three days; the App Store hands it to the app again at each launch.

## The server checks every purchase

The crate checks nothing a server would: code on a device can be changed
by whoever holds it. Each `Transaction` carries its `Proof`:

| Store | Proof | The server |
|---|---|---|
| App Store | the transaction as a JWS Apple signed (`verified` says whether StoreKit's own check passed) | verifies the signature chain to Apple's root certificate, or looks it up with the App Store Server API |
| Google Play | the purchase token, the purchase JSON and its signature | looks the token up with the Play Developer API |

Tie a purchase to the user's account with `Options::account` (a UUID); it
comes back as `Transaction::account`. Track subscriptions on the server from
the stores' server notifications.

## In `.vs`

With the `dsl` feature, views import `viso::iap` and need no Rust of the
app's own:

```toml
[dependencies]
viso-iap = { version = "0.2", features = ["dsl"] }
```

```vs
import viso::iap::{Product, products, purchase, finish}

export component Shop {
    state items: List<Product> = []

    task load() -> Result<List<Product>, String> {
        await products(["coins.100", "pro.monthly"])
    }

    effect begin {
        start load() as loading {
            success (found) { items = found }
        }
    }

    view {
        Column {
            for item in items key item.id {
                Text("{item.title} {item.price}")
            }
        }
    }
}
```

`purchase(id, account)` answers a `Purchase` (`pending`, and the
`transaction` once paid); `finish` and `consume` take that transaction;
`entitlements()` and `restore()` list what the user owns, `owns(list, id)`
says whether a list holds a product; `subscriptions(ids)` answers each
`Status`; `next_transaction(seen)` waits for the next transaction the store
hands over, numbered from 1.

## Platforms

| Platform | Store | Notes |
|---|---|---|
| iOS 15+, tvOS 15+, macOS 12+ | App Store, StoreKit 2 | Xcode's `swiftc` builds the crate's Swift half |
| Android | Google Play, Play Billing 9 | the Play Store, signed in |
| Windows, Linux, web, watchOS, visionOS | unsupported | |

- **Apple.** StoreKit 2 is a Swift API: the crate's build script compiles
  `apple/Store.swift` and links it with the Swift runtime the system
  carries, naming the system's own libraries, so the app needs no Swift of
  its own nor an `@rpath`. On macOS that runtime's concurrency is the
  system's from macOS 12, so an app using the crate starts on macOS 12 and
  later. Products come from App Store Connect for the app's bundle id; a
  sandbox account (Settings › Developer on a device) buys without paying.
  A simulator without a StoreKit configuration finds no products.
- **Android.** The crate's `android/maven.txt` declares Play Billing, so
  `viso package` (and `viso build`, `viso run`) fetches it and its
  dependencies into the APK; its manifest adds the `BILLING` permission.
  The crate's Java (`android/java`) drives it. Products come from the Play
  Console for the app's id, once a build is uploaded to a testing track; a
  license tester buys without paying. A device without the Play Store, or
  with no account signed in to it, answers unsupported.
- Google Play does not tell a consumable from a non-consumable
  (`Kind::OneTime`): the app consumes what is used up. Its subscription
  statuses are only those in force (grace periods included); the server
  learns the rest from the Play Developer API.

## Installation

```toml
[dependencies]
viso-iap = "0.2"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
