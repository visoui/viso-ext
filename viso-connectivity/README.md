# viso-connectivity

[![crates.io](https://img.shields.io/crates/v/viso-connectivity.svg)](https://crates.io/crates/viso-connectivity)
[![docs.rs](https://docs.rs/viso-connectivity/badge.svg)](https://docs.rs/viso-connectivity)
[![license](https://img.shields.io/crates/l/viso-connectivity.svg)](#license)

Rust abstractions for querying the device's active network connection types —
Wi-Fi, ethernet, mobile, VPN, and more — plus a subscription for reacting to
connectivity changes.

This mirrors the feature set of Flutter's
[`connectivity_plus`](https://pub.dev/packages/connectivity_plus) plugin.

> **Note:** like `connectivity_plus`, this only tells you which *kinds* of
> network the device is attached to. A Wi-Fi or mobile connection does not
> guarantee reachability of any particular host — always confirm with a real
> request before relying on the network.

## Platform behavior:

- iOS / macOS: reads and observes the default network path through
  `Network.framework`'s `nw_path_monitor`. Change events are delivered on a
  dedicated dispatch queue.
- Linux: talks to NetworkManager over the system D-Bus
  (`org.freedesktop.NetworkManager`), mapping each entry of its
  `ActiveConnections` property to a connection type. Change events come from
  NetworkManager's `StateChanged` signal.
- Windows: reads WinRT `NetworkInformation` connection profiles, deriving the
  type from each profile's network adapter (IANA interface type) with
  WWAN/WLAN profile checks. Change events come from the
  `NetworkStatusChanged` event.
- Android: reads `ConnectivityManager` / `NetworkCapabilities` transports over
  JNI. Change events come from a `registerDefaultNetworkCallback` callback that
  calls back into Rust. It needs `android.permission.ACCESS_NETWORK_STATE`,
  which the crate's `android/manifest.xml` declares; Viso's packager merges it
  into a Viso app's manifest.
  - **Minimum API level: 26 (Android 8.0).** The bundled Java helper is loaded
    via `InMemoryDexClassLoader`, which requires API 26, so set `minSdk` to at
    least 26.
- Other platforms: unsupported; every call returns `Error::Unsupported`.

The change callback runs on a background thread or the platform's notification
queue (a native context, not an async task), so it can do blocking work
(logging, disk writes, etc.) without freezing the UI.

## Return-value semantics

`check` returns *every* currently-active connection type. The returned list is
never empty; when the device is fully offline it contains exactly
`[ConnectivityType::None]`. This mirrors Flutter's `connectivity_plus`.

## Examples

Reading the current connection types is synchronous:

```rust
use viso_connectivity::{Connectivity, ConnectivityType};

let connectivity = Connectivity::new();

let types = connectivity.check().expect("failed to read connectivity");
if types == [ConnectivityType::None] {
    println!("offline");
} else {
    println!("active connections: {types:?}");
}
```

`check` returns a `Vec<ConnectivityType>`:

```rust
pub enum ConnectivityType {
    Bluetooth,
    Wifi,
    Ethernet,
    Mobile,
    Vpn,
    Satellite,
    Other,
    None,
}
```

## Subscribing to changes

`watch` invokes your callback on every connectivity change. It runs on a
background thread / platform queue and may fire many times. It returns a
`Subscription` that cancels the watch when dropped, so you must keep it alive for
as long as you want updates:

```rust
use viso_connectivity::Connectivity;

let connectivity = Connectivity::new();

let subscription = connectivity
    .watch(|types| {
        // Runs on a background thread.
        println!("connectivity changed: {types:?}");
    })
    .expect("failed to start watching connectivity");

// ... keep `subscription` alive while you want updates ...

// Dropping it cancels the watch; or cancel explicitly:
subscription.cancel();
```

Because the `Subscription` is `#[must_use]`, dropping it immediately (e.g. not
binding the return value) would cancel the watch right away — bind it to a
variable that lives as long as you need the updates.

## Installation

```toml
[dependencies]
viso-connectivity = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
