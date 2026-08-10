# viso-network

[![crates.io](https://img.shields.io/crates/v/viso-network.svg)](https://crates.io/crates/viso-network)
[![docs.rs](https://docs.rs/viso-network/badge.svg)](https://docs.rs/viso-network)
[![license](https://img.shields.io/crates/l/viso-network.svg)](#license)

A Rust library to read the connected Wi-Fi network's name, addresses, subnet
mask, gateway, and broadcast address across multiple platforms.

Supports iOS, macOS, Windows, Android, and Linux. The web/wasm target is
**not** supported.

This mirrors the feature set of Flutter's
[`network_info_plus`](https://pub.dev/packages/network_info_plus) plugin.

The API is synchronous and one-shot: every getter reads a fresh value and
returns `Result<Option<String>>`. Nothing is cached.

```rust,no_run
use viso_network::NetworkInfo;

let info = NetworkInfo::new();

// 名称 (SSID) — permission-gated on most platforms (see below).
if let Some(ssid) = info.wifi_name()? {
    println!("SSID: {ssid}");
}

// 接入点 MAC (BSSID)
if let Some(bssid) = info.wifi_bssid()? {
    println!("BSSID: {bssid}");
}

// 地址信息 — generally available without a permission prompt.
println!("IPv4:      {:?}", info.wifi_ip()?);
println!("IPv6:      {:?}", info.wifi_ipv6()?);
println!("子网掩码:   {:?}", info.wifi_submask()?);
println!("网关:       {:?}", info.wifi_gateway_ip()?);
println!("广播地址:   {:?}", info.wifi_broadcast()?);
# Ok::<(), viso_network::Error>(())
```

## Return-value semantics

Every getter returns:

- `Ok(Some(value))` — the value was read.
- `Ok(None)` — the value can't be determined right now: the device isn't
  connected to Wi-Fi, or the OS withholds the SSID/BSSID because a required
  permission/entitlement is missing.
- `Err(_)` — talking to the platform itself failed.

This mirrors Flutter's `network_info_plus`, whose getters all return
`Future<String?>`.

> **Note:** reading the Wi-Fi **name (SSID)** and **BSSID** is permission-gated
> on most platforms, while the address getters (IP, IPv6, subnet, gateway,
> broadcast) are generally available without those permissions. If `wifi_name`
> returns `Ok(None)` but `wifi_ip` returns a value, you're most likely missing
> the location permission / Wi-Fi entitlement — see the setup below.

## Platform behavior

- **iOS**: SSID/BSSID via the (synchronous) CaptiveNetwork
  `CNCopyCurrentNetworkInfo`; addresses via `getifaddrs`; gateway via the
  routing socket.
- **macOS**: SSID/BSSID via CoreWLAN's `CWWiFiClient` (interface `en0`);
  addresses via `getifaddrs`; gateway via the routing socket.
- **Linux**: talks to NetworkManager over the system D-Bus
  (`org.freedesktop.NetworkManager`).
- **Windows**: reads the current Wi-Fi association via `wlanapi`
  (`WlanQueryInterface`) and the matching adapter's addresses via `iphlpapi`
  (`GetAdaptersAddresses`).
- **Android**: reads `WifiManager` / `ConnectivityManager` over JNI through a
  small bundled Java helper.
  - **Minimum API level: 26 (Android 8.0).** The helper is loaded via
    `InMemoryDexClassLoader`, which requires API 26, so set `minSdk` to at
    least 26.
- **Other platforms**: unsupported; every call returns `Error::Unsupported`.

## Permissions & setup

### Android

Reading the SSID/BSSID requires a location permission, and from Android 8.0
location services must also be enabled. The crate's `android/manifest.xml`
declares the Wi-Fi and network state permissions, merged into a Viso app's
manifest by its packager; the location one is `location` under
`[package.permissions]` in `Viso.toml`. Another app declares them in
`AndroidManifest.xml`:

```xml
<uses-permission android:name="android.permission.ACCESS_WIFI_STATE" />
<uses-permission android:name="android.permission.ACCESS_NETWORK_STATE" />
<!-- Needed to read the SSID/BSSID at runtime. -->
<uses-permission android:name="android.permission.ACCESS_FINE_LOCATION" />
```

Request `ACCESS_FINE_LOCATION` at runtime before calling `wifi_name` /
`wifi_bssid`; without it the OS redacts the value and those getters return
`Ok(None)`.

### iOS

Add the **Access WiFi Information** capability to your app (Xcode → Signing &
Capabilities), which adds the entitlement:

```xml
<key>com.apple.developer.networking.HotspotConfiguration</key>
<true/>
```

On iOS 13+ reading the SSID/BSSID also requires an active location
authorization, so add a usage description to `Info.plist` and request location
access:

```xml
<key>NSLocationWhenInUseUsageDescription</key>
<string>Used to read the connected Wi-Fi network name.</string>
```

### macOS

No special entitlement is needed to read the SSID via CoreWLAN in a normal
(non-sandboxed) app. Sandboxed apps must enable the appropriate network
entitlements.

### Linux

Requires NetworkManager to be running and reachable on the system D-Bus
(the default on most desktop distributions).

### Windows

No extra setup — the required Wi-Fi association and adapter data are read
through the standard `wlanapi` / `iphlpapi` system libraries.

## Example

A runnable example prints all seven fields:

```sh
cargo run -p viso-network --example wifi_info
```

## Installation

```toml
[dependencies]
viso-network = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
