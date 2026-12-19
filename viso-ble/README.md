# viso-ble

[![crates.io](https://img.shields.io/crates/v/viso-ble.svg)](https://crates.io/crates/viso-ble)
[![docs.rs](https://docs.rs/viso-ble/badge.svg)](https://docs.rs/viso-ble)
[![license](https://img.shields.io/crates/l/viso-ble.svg)](#license)

A Rust library to access native Bluetooth Low Energy (BLE / GATT) across multiple platforms.

Supports iOS, macOS, Windows, Android, and Linux. The web/wasm target is **not** supported.

Every operation that waits on the radio or the OS hands back a `Reply<T>` at once and runs on a
thread of its own, so a UI thread never blocks on a device. A `Reply` is a future any executor can
await (in a Viso app, `cx.spawn_then`), or code without one polls it with `Reply::try_take`.
Continuous feeds (scan results, notifications, connection- and adapter-state changes) are delivered
to a callback, on a background thread, for as long as you hold the `Subscription` their reply
carries. Failures are `viso_common::ServiceError`s (`Denied`, `Disabled`, `TimedOut`,
`Unsupported`, `Failed`).

```rust,no_run
# async fn run() -> viso_ble::ServiceResult<()> {
use viso_ble::{Bluetooth, ScanFilter, WriteType, uuid16};

let bt = Bluetooth::new();

// Scan — hold the `Subscription` alive to keep receiving advertisements.
bt.start_scan(ScanFilter::default()).await?;
let sub = bt
    .watch_scan_results(|adv| {
        let name = adv.adv_name.as_deref().unwrap_or("(unknown)");
        println!("{} “{}” {} dBm", adv.device_id.0, name, adv.rssi);
    })
    .await?;
// … later
drop(sub);
bt.stop_scan().await?;

// Connect and control a device.
let device = bt.device(viso_ble::DeviceId("AA:BB:CC:DD:EE:FF".into()));
device.connect().await?;
device.discover_services().await?;

// 设备名 — the OS-visible name of the connected device.
if let Some(name) = device.platform_name().await? {
    println!("name: {name}");
}

// 电量 — reads Battery Service 0x180F / Battery Level 0x2A19 for you.
println!("battery: {}%", device.read_battery_level().await?);

// 控制 — write a characteristic (e.g. a vendor control point).
let service = uuid16(0xFFF0);
let control = uuid16(0xFFF1);
device
    .write_characteristic(service, control, &[0x01], WriteType::WithResponse)
    .await?;

device.disconnect().await?;
# Ok(())
# }
```

In a Viso event handler:

```rust,ignore
let device = bt.device(id);
cx.spawn_then(device.read_battery_level(), move |cx, level| {
    // write `level` into the app's state
});
```

See [`examples/scan.rs`](examples/scan.rs) for a fuller scan → connect → read-name → read-battery example.

## Features

The three headline capabilities:

- **设备名 (device name)** — advertised name from a scan (`ScanResult::adv_name`) and the
  OS-visible name of a connected device (`Device::platform_name`).
- **电量 (battery level)** — `Device::read_battery_level()` reads the standard Battery Service
  (`0x180F`) / Battery Level characteristic (`0x2A19`) and returns the percentage as a `u8`. It is
  just a convenience wrapper over the generic GATT read, so any device following the standard works.
- **控制 (control)** — connect / disconnect, discover services, read / write characteristics and
  descriptors, subscribe to notifications (`watch_characteristic`), read RSSI, and request an MTU.

## Usage on iOS / macOS

CoreBluetooth requires a usage-description string. In a Viso app, give it as
`bluetooth` under `[package.permissions]` in `Viso.toml`; otherwise add the
following to your app's `Info.plist`:

```xml
<key>NSBluetoothAlwaysUsageDescription</key>
<string>Insert your usage description here.</string>
```

The backend runs `CBCentralManager` on a dedicated worker thread that owns its own `CFRunLoop`,
so it works from any thread and does not require a UIKit/AppKit run loop.

## Usage on Android

The crate's `android/manifest.xml` declares these permissions; Viso's packager
merges it into a Viso app's manifest. Another app adds them to its
`AndroidManifest.xml`:

```xml
<manifest ... >
  <!-- Android 12 (API 31) and above -->
  <uses-permission android:name="android.permission.BLUETOOTH_SCAN"
      android:usesPermissionFlags="neverForLocation" />
  <uses-permission android:name="android.permission.BLUETOOTH_CONNECT" />

  <!-- Android 11 (API 30) and below -->
  <uses-permission android:name="android.permission.BLUETOOTH" android:maxSdkVersion="30" />
  <uses-permission android:name="android.permission.BLUETOOTH_ADMIN" android:maxSdkVersion="30" />
  <uses-permission android:name="android.permission.ACCESS_FINE_LOCATION" android:maxSdkVersion="30" />
</manifest>
```

The runtime permissions (`BLUETOOTH_SCAN` / `BLUETOOTH_CONNECT` on API 31+) are requested for you
the first time you scan; the bundled `BlePermissionFragment` drives the request dialog.

### Minimum API level

The minimum supported Android API level is **26 (Android 8.0)**: the bundled Java helper is loaded
via `InMemoryDexClassLoader`, which requires API 26. Set `minSdk` to at least 26 in your app.

`create_bond` / `remove_bond` and `request_mtu` are Android-only and return
`Error::Unsupported` on other platforms.

## Usage on Linux

Linux support is built on [BlueZ], reached over the system D-Bus. No setup is required beyond having
BlueZ installed and running — it is present by default on most desktop distributions.

A few platform notes:

- **Permissions**: the Linux desktop has no per-application Bluetooth grant to query, so
  permissions are implicit — access is governed by BlueZ / D-Bus policy.
- **Scan filters**: `with_services` is pushed down to BlueZ via `SetDiscoveryFilter`; the remaining
  criteria (names, remote IDs) are applied client-side.
- **MTU / bonding**: `request_mtu` is a no-op (BlueZ negotiates the MTU itself); pairing is handled
  by the BlueZ agent rather than per-call bonding APIs.

[BlueZ]: https://www.bluez.org/

## Usage on Windows

Windows support is built on the WinRT `Windows.Devices.Bluetooth` APIs. No manifest entry is
required for a desktop app; a packaged (MSIX) app must declare the `bluetooth` device capability in
its manifest.

## Installation

```toml
[dependencies]
viso-ble = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
