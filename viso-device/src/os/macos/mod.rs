//! macOS backend.
//!
//! A port of the reference plugin's `DeviceInfoPlusMacosPlugin.swift`:
//!
//! * `sysctl` (via `libc::sysctlbyname`) provides the host name, architecture
//!   (`hw.machine`), hardware model (`hw.model`), kernel type (`kern.ostype`),
//!   kernel version (`kern.version`), active CPU count (`hw.availcpu`), physical
//!   memory (`hw.memsize`) and CPU frequency (`hw.cpufrequency`).
//! * `NSProcessInfo` provides the OS version string and its numeric components.
//! * SystemConfiguration's `SCDynamicStoreCopyComputerName` provides the
//!   user-assigned computer name (falling back to `kern.hostname`).
//! * IOKit's `IOPlatformExpertDevice` provides the hardware UUID.
//! * [`model_names`] maps the hardware model to a commercial model name.

mod model_names;

use std::ffi::{CStr, c_char, c_void};
use std::ptr;

use objc2_core_foundation::{CFRetained, CFString, CFType};
use objc2_foundation::NSProcessInfo;

use crate::{DeviceInfo, MacOsDeviceInfo, Result};

pub(crate) fn device_info() -> Result<DeviceInfo> {
    let process = NSProcessInfo::processInfo();
    let version = process.operatingSystemVersion();

    let model = sysctl_string("hw.model").unwrap_or_default();
    let model_name = model_names::get_mac_model_name(&model).to_string();

    Ok(DeviceInfo::MacOs(MacOsDeviceInfo {
        // `Host.current().localizedName` in the reference; the underlying source
        // is `SCDynamicStoreCopyComputerName`, falling back to `kern.hostname`.
        computer_name: computer_name()
            .or_else(|| sysctl_string("kern.hostname"))
            .unwrap_or_default(),
        host_name: sysctl_string("kern.ostype").unwrap_or_default(),
        arch: sysctl_string("hw.machine").unwrap_or_default(),
        model,
        model_name,
        kernel_version: sysctl_string("kern.version").unwrap_or_default(),
        os_release: process.operatingSystemVersionString().to_string(),
        major_version: version.majorVersion as i64,
        minor_version: version.minorVersion as i64,
        patch_version: version.patchVersion as i64,
        active_cpus: sysctl_i32("hw.availcpu").unwrap_or(0) as i64,
        memory_size: sysctl_u64("hw.memsize").unwrap_or(0) as i64,
        // `hw.cpufrequency` is absent on Apple Silicon; the reference reports 0.
        cpu_frequency: sysctl_i64("hw.cpufrequency").unwrap_or(0),
        system_guid: system_guid(),
    }))
}

/// Reads a string-valued sysctl by name (e.g. `"hw.model"`), returning `None` if
/// the name is unknown or the value can't be read.
fn sysctl_string(name: &str) -> Option<String> {
    let cname = std::ffi::CString::new(name).ok()?;

    // First query the size, then the value.
    let mut size: libc::size_t = 0;
    // SAFETY: passing a null value buffer asks `sysctlbyname` for the size only.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            ptr::null_mut(),
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size == 0 {
        return None;
    }

    let mut buf = vec![0u8; size];
    // SAFETY: `buf` has `size` bytes; `sysctlbyname` fills at most that many.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            buf.as_mut_ptr() as *mut c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 {
        return None;
    }

    // The value is a NUL-terminated C string; trim at the first NUL.
    let cstr = CStr::from_bytes_until_nul(&buf).ok()?;
    Some(cstr.to_string_lossy().into_owned())
}

/// Reads a fixed-width sysctl value of type `T` by name. Returns `None` unless
/// the kernel hands back exactly `size_of::<T>()` bytes.
fn sysctl_value<T: Copy>(name: &str) -> Option<T> {
    let cname = std::ffi::CString::new(name).ok()?;
    let mut value: T = unsafe { std::mem::zeroed() };
    let mut size: libc::size_t = std::mem::size_of::<T>();
    // SAFETY: `value` has room for `size` bytes; `sysctlbyname` writes at most
    // that many and updates `size` with the amount actually written.
    let rc = unsafe {
        libc::sysctlbyname(
            cname.as_ptr(),
            &mut value as *mut T as *mut c_void,
            &mut size,
            ptr::null_mut(),
            0,
        )
    };
    if rc != 0 || size != std::mem::size_of::<T>() {
        return None;
    }
    Some(value)
}

fn sysctl_i32(name: &str) -> Option<i32> {
    sysctl_value::<i32>(name)
}

fn sysctl_i64(name: &str) -> Option<i64> {
    sysctl_value::<i64>(name)
}

fn sysctl_u64(name: &str) -> Option<u64> {
    sysctl_value::<u64>(name)
}

// SystemConfiguration entry point for the user-assigned computer name.
#[link(name = "SystemConfiguration", kind = "framework")]
unsafe extern "C-unwind" {
    fn SCDynamicStoreCopyComputerName(
        store: *const c_void,
        name_encoding: *mut u32,
    ) -> *const CFString;
}

/// The user-assigned computer name (System Settings → General → About → Name),
/// via `SCDynamicStoreCopyComputerName`. `None` if unavailable.
fn computer_name() -> Option<String> {
    // SAFETY: passing null for both the store and the encoding pointer is the
    // documented way to read the current computer name. The result follows the
    // CF "Copy" rule (a +1 reference we own), so wrap it in `CFRetained`.
    unsafe {
        let raw = SCDynamicStoreCopyComputerName(ptr::null(), ptr::null_mut());
        let name = ptr::NonNull::new(raw as *mut CFString).map(|p| CFRetained::from_raw(p))?;
        Some(name.to_string())
    }
}

// IOKit entry points + constants for reading the platform UUID.
#[link(name = "IOKit", kind = "framework")]
unsafe extern "C-unwind" {
    fn IOServiceMatching(name: *const c_char) -> *mut CFType;
    fn IOServiceGetMatchingService(main_port: u32, matching: *mut CFType) -> u32;
    fn IORegistryEntryCreateCFProperty(
        entry: u32,
        key: *const CFString,
        allocator: *const c_void,
        options: u32,
    ) -> *mut CFType;
    fn IOObjectRelease(object: u32) -> i32;
}

/// The hardware UUID from IOKit's `IOPlatformExpertDevice`, if available. Mirrors
/// the reference plugin's `SystemUUID.getSystemUUID()`.
fn system_guid() -> Option<String> {
    const IO_PLATFORM_UUID_KEY: &str = "IOPlatformUUID";
    // `kIOMainPortDefault` (and its predecessor `kIOMasterPortDefault`) is 0.
    const MAIN_PORT_DEFAULT: u32 = 0;

    // SAFETY: standard IOKit lookup. `IOServiceGetMatchingService` consumes the
    // matching dictionary reference, so we do not release it ourselves. The
    // returned service is an `io_object_t` we release with `IOObjectRelease`.
    unsafe {
        let matching = IOServiceMatching(c"IOPlatformExpertDevice".as_ptr());
        if matching.is_null() {
            return None;
        }
        let service = IOServiceGetMatchingService(MAIN_PORT_DEFAULT, matching);
        if service == 0 {
            return None;
        }

        let key = CFString::from_str(IO_PLATFORM_UUID_KEY);
        let raw = IORegistryEntryCreateCFProperty(service, &*key, ptr::null(), 0);
        IOObjectRelease(service);

        // `IORegistryEntryCreateCFProperty` follows the "Create" rule (+1).
        let value = ptr::NonNull::new(raw).map(|p| CFRetained::from_raw(p))?;
        // The property is a `CFString`; reinterpret and read it.
        let string = value.downcast_ref::<CFString>()?;
        Some(string.to_string())
    }
}
