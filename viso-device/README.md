# viso-device

[![crates.io](https://img.shields.io/crates/v/viso-device.svg)](https://crates.io/crates/viso-device)
[![docs.rs](https://docs.rs/viso-device/badge.svg)](https://docs.rs/viso-device)
[![license](https://img.shields.io/crates/l/viso-device.svg)](#license)

Rust abstractions for reading device and operating-system information —
manufacturer, model, OS version, memory, disk, and platform-specific
identifiers.

This mirrors the feature set of Flutter's
[`device_info_plus`](https://pub.dev/packages/device_info_plus) plugin.

Unlike the other `viso-*` plugins, **each platform exposes a different set of
fields**, so this crate does not share a single getter contract across
platforms. Instead every platform has its own info struct
(`AndroidDeviceInfo`, `IosDeviceInfo`, `MacOsDeviceInfo`, `LinuxDeviceInfo`,
`WindowsDeviceInfo`), and the single entry point `device_info()` returns the
`DeviceInfo` variant for the platform it's running on.

## Platform behavior

- **Android**: reads `android.os.Build`, `ActivityManager.MemoryInfo`, `StatFs`,
  `PackageManager` features, and `Settings.Global.DEVICE_NAME` over JNI through a
  small bundled Java helper.
  - **Minimum API level: 26 (Android 8.0).** The bundled Java helper is loaded
    via `InMemoryDexClassLoader`, which requires API 26, so set `minSdk` to at
    least 26.
- **iOS**: reads `UIDevice` and `NSProcessInfo` (via `objc2`), the POSIX
  `uname`, `statfs` for disk, and a Mach `host_statistics` call for available
  memory. A bundled lookup table maps the machine identifier (e.g.
  `"iPhone16,2"`) to a commercial model name (e.g. `"iPhone 15 Pro Max"`).
  - `UIDevice` must be touched on the main thread, so reads hop onto it
    internally; this is transparent to callers.
- **macOS**: reads the hardware / kernel facts from `sysctl`, the OS version
  from `NSProcessInfo`, the user-assigned computer name from
  SystemConfiguration, and the hardware UUID from IOKit
  (`IOPlatformExpertDevice`). A bundled lookup table maps the `hw.model`
  identifier to a commercial model name.
- **Linux**: parses `/etc/os-release` (falling back to `/usr/lib/os-release`),
  `/etc/lsb-release`, and `/etc/machine-id`.
- **Windows**: reads `GetSystemInfo`, `GetComputerNameExW`, `GetUserNameW`,
  `GetPhysicallyInstalledSystemMemory`, and `RtlGetVersion`, plus registry
  values under `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion` and
  `HKLM\SOFTWARE\Microsoft\SQMClient`.

Fields that simply can't be determined right now are represented as `None` or an
empty default within the returned struct, not as an error. Unsupported platforms
return `Error::Unsupported`.

## Example

Reading device information is synchronous:

```rust
use viso_device::{device_info, DeviceInfo};

match device_info()? {
    DeviceInfo::Android(info) => println!("Android {}", info.model),
    DeviceInfo::Ios(info) => println!("iOS {}", info.model_name),
    DeviceInfo::MacOs(info) => println!("macOS {}", info.model_name),
    DeviceInfo::Linux(info) => println!("Linux {}", info.pretty_name),
    DeviceInfo::Windows(info) => println!("Windows {}", info.product_name),
}
# Ok::<(), viso_device::Error>(())
```

A runnable example that prints every field for the current platform lives in
[`examples/device_info.rs`](examples/device_info.rs):

```sh
cargo run -p viso-device --example device_info
```

## Installation

```toml
[dependencies]
viso-device = "0.1"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
