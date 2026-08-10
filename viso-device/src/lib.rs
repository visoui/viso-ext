//! Multi-platform abstractions for reading device and operating-system
//! information.
//!
//! This mirrors the feature set of Flutter's
//! [`device_info_plus`](https://pub.dev/packages/device_info_plus) plugin.
//!
//! Unlike Flutter's other plugins, each platform exposes a **different** set of
//! fields, so this crate does not share a single getter contract across
//! platforms. Instead each platform has its own info struct
//! ([`AndroidDeviceInfo`], [`IosDeviceInfo`], [`MacOsDeviceInfo`],
//! [`LinuxDeviceInfo`], [`WindowsDeviceInfo`]), and the single entry point
//! [`device_info`] returns the [`DeviceInfo`] variant for the platform it's
//! running on:
//!
//! ```rust,no_run
//! use viso_device::{device_info, DeviceInfo};
//!
//! match device_info()? {
//!     DeviceInfo::Android(info) => println!("Android {}", info.model),
//!     DeviceInfo::Ios(info) => println!("iOS {}", info.model_name),
//!     DeviceInfo::MacOs(info) => println!("macOS {}", info.model_name),
//!     DeviceInfo::Linux(info) => println!("Linux {}", info.pretty_name),
//!     DeviceInfo::Windows(info) => println!("Windows {}", info.product_name),
//!     // `DeviceInfo` is `#[non_exhaustive]`; handle future platforms too.
//!     _ => println!("unknown platform"),
//! }
//! # Ok::<(), viso_device::Error>(())
//! ```
//!
//! Here's how each platform is implemented, in case you're curious:
//!
//! * **Android**: reads `android.os.Build` / `ActivityManager` / `StatFs` /
//!   `Settings.Global` over JNI through a small bundled Java helper.
//!   **Minimum API level: 26 (Android 8.0)**.
//! * **iOS**: `UIDevice` + `NSProcessInfo` (via `objc2`), `uname`, `statfs`, and
//!   a Mach `host_statistics` call for available memory. A bundled lookup table
//!   maps the machine identifier to a commercial model name.
//! * **macOS**: `sysctl` for the hardware/kernel fields, `NSProcessInfo` for the
//!   OS version, and IOKit for the system GUID. A bundled lookup table maps the
//!   `hw.model` identifier to a commercial model name.
//! * **Linux**: parses `/etc/os-release` (falling back to
//!   `/usr/lib/os-release`), `/etc/lsb-release`, and `/etc/machine-id`.
//! * **Windows**: `GetSystemInfo` / `GetComputerNameExW` / `GetUserNameW` /
//!   `GetPhysicallyInstalledSystemMemory` / `RtlGetVersion`, plus registry reads
//!   under `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion` and
//!   `HKLM\SOFTWARE\Microsoft\SQMClient`.
//! * **Other platforms**: unsupported; [`device_info`] returns
//!   [`Error::Unsupported`].

mod error;
mod os;

pub use error::{Error, Result};

/// Device information for the platform the code is running on.
///
/// Obtain one with [`device_info`], then `match` to reach the platform-specific
/// fields.
#[derive(Clone, Debug)]
#[non_exhaustive]
// Each variant is only ever constructed on its own platform, so the unused
// variants' size doesn't matter — boxing would only add indirection to the
// public API for no runtime benefit.
#[allow(clippy::large_enum_variant)]
pub enum DeviceInfo {
    /// Android device information.
    Android(AndroidDeviceInfo),
    /// iOS device information.
    Ios(IosDeviceInfo),
    /// macOS device information.
    MacOs(MacOsDeviceInfo),
    /// Linux device information.
    Linux(LinuxDeviceInfo),
    /// Windows device information.
    Windows(WindowsDeviceInfo),
}

/// Reads all device information for the current platform.
///
/// Returns [`Error::Unsupported`] on platforms this crate doesn't support, and
/// another [`Error`] variant if talking to the platform fails. Fields that
/// simply can't be determined right now are represented as `None` or an empty
/// default within the returned struct, not as an error.
pub fn device_info() -> Result<DeviceInfo> {
    os::device_info()
}

/// Version values obtained from Android's `android.os.Build.VERSION`.
///
/// Mirrors Flutter's `AndroidBuildVersion`.
#[derive(Clone, Debug, Default)]
pub struct AndroidBuildVersion {
    /// The base OS build the product is based on (`BASE_OS`, API 23+).
    pub base_os: Option<String>,
    /// The current development codename, or `"REL"` on a release build.
    pub codename: String,
    /// The internal value used by the underlying source control (`INCREMENTAL`).
    pub incremental: String,
    /// The developer preview revision of a prerelease SDK (`PREVIEW_SDK_INT`, API 23+).
    pub preview_sdk_int: Option<i32>,
    /// The user-visible version string (`RELEASE`), e.g. `"14"`.
    pub release: String,
    /// The user-visible SDK version of the framework (`SDK_INT`), e.g. `34`.
    pub sdk_int: i32,
    /// The security patch level (`SECURITY_PATCH`, API 23+), e.g. `"2024-01-05"`.
    pub security_patch: Option<String>,
}

/// Information derived from `android.os.Build` and related system services.
///
/// Mirrors Flutter's `AndroidDeviceInfo`.
#[derive(Clone, Debug, Default)]
pub struct AndroidDeviceInfo {
    /// The `android.os.Build.VERSION` values.
    pub version: AndroidBuildVersion,
    /// The name of the underlying board (`BOARD`).
    pub board: String,
    /// The system bootloader version number (`BOOTLOADER`).
    pub bootloader: String,
    /// The consumer-visible brand the product is associated with (`BRAND`).
    pub brand: String,
    /// The name of the industrial design (`DEVICE`).
    pub device: String,
    /// A build ID string meant for displaying to the user (`DISPLAY`).
    pub display: String,
    /// A string that uniquely identifies this build (`FINGERPRINT`).
    pub fingerprint: String,
    /// The name of the hardware (`HARDWARE`).
    pub hardware: String,
    /// Hostname the build was produced on (`HOST`).
    pub host: String,
    /// Either a changelist number, or a label like `"M4-rc20"` (`ID`).
    pub id: String,
    /// The manufacturer of the product/hardware (`MANUFACTURER`).
    pub manufacturer: String,
    /// The end-user-visible name for the end product (`MODEL`).
    pub model: String,
    /// The name of the overall product (`PRODUCT`).
    pub product: String,
    /// The device name, from `Settings.Global.DEVICE_NAME` (API 25+; empty otherwise).
    pub name: String,
    /// An ordered list of 32-bit ABIs supported by this device (API 21+).
    pub supported_32_bit_abis: Vec<String>,
    /// An ordered list of 64-bit ABIs supported by this device (API 21+).
    pub supported_64_bit_abis: Vec<String>,
    /// An ordered list of ABIs supported by this device (API 21+).
    pub supported_abis: Vec<String>,
    /// Comma-separated tags describing the build (`TAGS`), e.g. `"release-keys"`.
    pub tags: String,
    /// The type of build (`TYPE`), e.g. `"user"` or `"eng"`.
    pub r#type: String,
    /// `false` if the app is running on a physical device (best-effort emulator detection).
    pub is_physical_device: bool,
    /// Available free bytes on the data partition (`StatFs.getFreeBytes`).
    pub free_disk_size: i64,
    /// Total bytes on the data partition (`StatFs.getTotalBytes`).
    pub total_disk_size: i64,
    /// The system features present on this device (`PackageManager.getSystemAvailableFeatures`).
    pub system_features: Vec<String>,
    /// Whether the device is running in a low-RAM configuration.
    pub is_low_ram_device: bool,
    /// Total physical RAM, in megabytes (`ActivityManager.MemoryInfo.totalMem`).
    pub physical_ram_size: i64,
    /// Currently available RAM, in megabytes (`ActivityManager.MemoryInfo.availMem`).
    pub available_ram_size: i64,
}

/// The values returned by the POSIX `uname` call on iOS.
///
/// Mirrors Flutter's `IosUtsname`.
#[derive(Clone, Debug, Default)]
pub struct IosUtsname {
    /// Operating system name (e.g. `"Darwin"`).
    pub sysname: String,
    /// Network node hostname.
    pub nodename: String,
    /// Release level of the operating system.
    pub release: String,
    /// Version level of the operating system.
    pub version: String,
    /// Hardware type (e.g. `"iPhone16,2"`).
    pub machine: String,
}

/// Information derived from `UIDevice` and related iOS APIs.
///
/// Mirrors Flutter's `IosDeviceInfo`.
#[derive(Clone, Debug, Default)]
pub struct IosDeviceInfo {
    /// Device name, as set by the user (`UIDevice.name`).
    pub name: String,
    /// The name of the operating system running on the device (`UIDevice.systemName`).
    pub system_name: String,
    /// The current version of the operating system (`UIDevice.systemVersion`).
    pub system_version: String,
    /// The generic device model (`UIDevice.model`), e.g. `"iPhone"`.
    pub model: String,
    /// The commercial model name looked up from the machine identifier,
    /// e.g. `"iPhone 15 Pro"`. Falls back to `"Unknown device"`.
    pub model_name: String,
    /// The model as a localized string (`UIDevice.localizedModel`).
    pub localized_model: String,
    /// A UUID that uniquely identifies the device to the app's vendor, if available.
    pub identifier_for_vendor: Option<String>,
    /// `false` if the app is running in a simulator.
    pub is_physical_device: bool,
    /// Total physical RAM, in megabytes (`NSProcessInfo.physicalMemory`).
    pub physical_ram_size: i64,
    /// Currently available RAM, in megabytes (via Mach `host_statistics`), if readable.
    pub available_ram_size: Option<i64>,
    /// Whether the process is an iOS app running on a Mac (`NSProcessInfo.isiOSAppOnMac`).
    pub is_ios_app_on_mac: bool,
    /// Whether the process is an iOS app running on Vision (`NSProcessInfo.isiOSAppOnVision`).
    pub is_ios_app_on_vision: bool,
    /// The values from the POSIX `uname` call.
    pub utsname: IosUtsname,
    /// Free bytes available on the home directory's filesystem, if readable.
    pub free_disk_size: Option<i64>,
    /// Total bytes of the home directory's filesystem, if readable.
    pub total_disk_size: Option<i64>,
}

/// Information derived from `sysctl`, `NSProcessInfo`, and IOKit on macOS.
///
/// Mirrors Flutter's `MacOsDeviceInfo`.
#[derive(Clone, Debug, Default)]
pub struct MacOsDeviceInfo {
    /// The user-assigned computer name (`SCDynamicStoreCopyComputerName`,
    /// falling back to `kern.hostname`).
    pub computer_name: String,
    /// The value of `kern.ostype` (i.e. `"Darwin"`), mirroring Flutter's `hostName`.
    pub host_name: String,
    /// The machine architecture from `hw.machine`, e.g. `"arm64"`.
    pub arch: String,
    /// The hardware model identifier from `hw.model`, e.g. `"MacBookPro18,2"`.
    pub model: String,
    /// The commercial model name looked up from `model`, e.g. `"MacBook Pro (16-inch, 2021)"`.
    /// Falls back to `"Unknown Model"`.
    pub model_name: String,
    /// The full kernel version string from `kern.version`.
    pub kernel_version: String,
    /// The operating-system version string (`NSProcessInfo.operatingSystemVersionString`).
    pub os_release: String,
    /// The major OS version component.
    pub major_version: i64,
    /// The minor OS version component.
    pub minor_version: i64,
    /// The patch OS version component.
    pub patch_version: i64,
    /// The number of active CPUs from `hw.availcpu`.
    pub active_cpus: i64,
    /// Physical memory in bytes from `hw.memsize`.
    pub memory_size: i64,
    /// CPU frequency in Hz from `hw.cpufrequency` (0 on Apple Silicon).
    pub cpu_frequency: i64,
    /// The hardware UUID from IOKit's `IOPlatformExpertDevice`, if available.
    pub system_guid: Option<String>,
}

/// Information parsed from `/etc/os-release`, `/etc/lsb-release`, and
/// `/etc/machine-id` on Linux.
///
/// Mirrors Flutter's `LinuxDeviceInfo`.
#[derive(Clone, Debug)]
pub struct LinuxDeviceInfo {
    /// A human-readable OS name (`NAME`), defaulting to `"Linux"`.
    pub name: String,
    /// A version string (`VERSION`, or `LSB_VERSION`), if present.
    pub version: Option<String>,
    /// A lower-case OS identifier (`ID`, or `DISTRIB_ID`), defaulting to `"linux"`.
    pub id: String,
    /// Space-separated identifiers of closely related operating systems (`ID_LIKE`).
    pub id_like: Option<Vec<String>>,
    /// The release codename (`VERSION_CODENAME`, or `DISTRIB_CODENAME`).
    pub version_codename: Option<String>,
    /// A version identifier (`VERSION_ID`, or `DISTRIB_RELEASE`).
    pub version_id: Option<String>,
    /// A pretty OS name (`PRETTY_NAME`, or `DISTRIB_DESCRIPTION`), defaulting to `"Linux"`.
    pub pretty_name: String,
    /// A build identifier (`BUILD_ID`).
    pub build_id: Option<String>,
    /// A variant name (`VARIANT`).
    pub variant: Option<String>,
    /// A lower-case variant identifier (`VARIANT_ID`).
    pub variant_id: Option<String>,
    /// The machine ID from `/etc/machine-id`.
    pub machine_id: Option<String>,
}

impl Default for LinuxDeviceInfo {
    fn default() -> Self {
        Self {
            name: "Linux".to_string(),
            version: None,
            id: "linux".to_string(),
            id_like: None,
            version_codename: None,
            version_id: None,
            pretty_name: "Linux".to_string(),
            build_id: None,
            variant: None,
            variant_id: None,
            machine_id: None,
        }
    }
}

/// Information derived from Win32 system calls and the registry on Windows.
///
/// Mirrors Flutter's `WindowsDeviceInfo`.
#[derive(Clone, Debug, Default)]
pub struct WindowsDeviceInfo {
    /// The fully-qualified DNS computer name (`GetComputerNameExW`).
    pub computer_name: String,
    /// The number of logical processors (`SYSTEM_INFO.dwNumberOfProcessors`).
    pub number_of_cores: u32,
    /// Physically installed system memory, in megabytes.
    pub system_memory_in_megabytes: u64,
    /// The name of the currently logged-in user (`GetUserNameW`).
    pub user_name: String,
    /// The major OS version (`RtlGetVersion`).
    pub major_version: u32,
    /// The minor OS version (`RtlGetVersion`).
    pub minor_version: u32,
    /// The OS build number (`RtlGetVersion`).
    pub build_number: u32,
    /// The operating-system platform identifier (`RtlGetVersion`).
    pub platform_id: u32,
    /// The service-pack string (`RtlGetVersion.szCSDVersion`).
    pub csd_version: String,
    /// The major version number of the latest service pack installed.
    pub service_pack_major: u16,
    /// The minor version number of the latest service pack installed.
    pub service_pack_minor: u16,
    /// A bit mask identifying the product suites available on the system.
    pub suit_mask: u16,
    /// Any additional information about the system (`RtlGetVersion.wProductType`).
    pub product_type: u8,
    /// Reserved; always `0` (mirrors Flutter).
    pub reserved: u8,
    /// The `BuildLab` registry value.
    pub build_lab: String,
    /// The `BuildLabEx` registry value.
    pub build_lab_ex: String,
    /// The `DigitalProductId` registry value (raw bytes).
    pub digital_product_id: Vec<u8>,
    /// The `DisplayVersion` registry value, e.g. `"22H2"`.
    pub display_version: String,
    /// The `EditionID` registry value, e.g. `"Professional"`.
    pub edition_id: String,
    /// The install date as a Unix timestamp in milliseconds (`InstallDate` registry value).
    pub install_date: i64,
    /// The `ProductId` registry value.
    pub product_id: String,
    /// The `ProductName` registry value (with `"10"` replaced by `"11"` on Windows 11).
    pub product_name: String,
    /// The `RegisteredOwner` registry value.
    pub registered_owner: String,
    /// The `ReleaseId` registry value.
    pub release_id: String,
    /// The device ID from `HKLM\SOFTWARE\Microsoft\SQMClient\MachineId`.
    pub device_id: String,
}
