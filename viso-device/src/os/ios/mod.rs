//! iOS backend.
//!
//! A port of the reference plugin's `FPPDeviceInfoPlusPlugin.m`:
//!
//! * `UIDevice` (via `objc2-ui-kit`) gives the name / system name / system
//!   version / model / localized model / vendor identifier.
//! * `NSProcessInfo` (via `objc2-foundation`) gives physical RAM, the
//!   `isiOSAppOnMac` / `isiOSAppOnVision` flags, and — on the simulator — the
//!   `SIMULATOR_MODEL_IDENTIFIER` used as the machine identifier.
//! * `uname(2)` fills the `utsname` fields; on a physical device its `machine`
//!   field is also the machine identifier.
//! * A Mach `host_statistics(HOST_VM_INFO)` call gives available RAM, and
//!   `statfs(NSHomeDirectory())` gives free / total disk space.
//! * [`model_names`] maps the machine identifier to a commercial model name.

mod model_names;

use std::ffi::CStr;

use dispatch2::run_on_main;
use objc2_foundation::{NSHomeDirectory, NSProcessInfo};
use objc2_ui_kit::UIDevice;

use crate::{DeviceInfo, IosDeviceInfo, IosUtsname, Result};

/// `true` unless this was built for the iOS simulator. The reference decides
/// this at compile time (`#if TARGET_OS_SIMULATOR`); the Rust equivalent is the
/// `ios-macabi` / simulator target ABI, which shows up as `target_abi = "sim"`.
const IS_PHYSICAL_DEVICE: bool = !cfg!(target_abi = "sim");

pub(crate) fn device_info() -> Result<DeviceInfo> {
    // `UIDevice` is main-thread-only (its bindings require a `MainThreadMarker`),
    // so gather everything on the main thread. The non-UIKit reads (uname,
    // statfs, Mach, `NSProcessInfo`) are thread-agnostic but ride along here for
    // simplicity.
    run_on_main(build_device_info)
}

fn build_device_info(mtm: objc2::MainThreadMarker) -> Result<DeviceInfo> {
    let device = UIDevice::currentDevice(mtm);
    let process = NSProcessInfo::processInfo();

    let uts = read_utsname();

    // On a physical device the machine identifier is `uname().machine`; on the
    // simulator it's the `SIMULATOR_MODEL_IDENTIFIER` environment variable.
    let machine = if IS_PHYSICAL_DEVICE {
        uts.machine.clone()
    } else {
        simulator_model_identifier(&process).unwrap_or_default()
    };

    // The `utsname` reported to the caller carries the resolved machine
    // identifier in its `machine` field, matching the reference.
    let utsname = IosUtsname {
        machine: machine.clone(),
        ..uts
    };

    let model_name = model_names::user_known_device_model(&machine).to_string();

    let identifier_for_vendor = device
        .identifierForVendor()
        .map(|uuid| uuid.UUIDString().to_string());

    let (free_disk_size, total_disk_size) = disk_sizes();

    Ok(DeviceInfo::Ios(IosDeviceInfo {
        name: device.name().to_string(),
        system_name: device.systemName().to_string(),
        system_version: device.systemVersion().to_string(),
        model: device.model().to_string(),
        model_name,
        localized_model: device.localizedModel().to_string(),
        identifier_for_vendor,
        is_physical_device: IS_PHYSICAL_DEVICE,
        // `physicalMemory` is bytes; the reference reports megabytes.
        physical_ram_size: (process.physicalMemory() / 1_048_576) as i64,
        available_ram_size: available_ram_in_mb(),
        is_ios_app_on_mac: process.isiOSAppOnMac(),
        is_ios_app_on_vision: is_ios_app_on_vision(&process),
        utsname,
        free_disk_size,
        total_disk_size,
    }))
}

/// Reads the `SIMULATOR_MODEL_IDENTIFIER` environment entry, if present.
fn simulator_model_identifier(process: &NSProcessInfo) -> Option<String> {
    let env = process.environment();
    let key = objc2_foundation::NSString::from_str("SIMULATOR_MODEL_IDENTIFIER");
    env.objectForKey(&key).map(|value| value.to_string())
}

/// Reads `NSProcessInfo.isiOSAppOnVision`, guarding on the iOS 26.1 availability
/// the reference uses. `objc2` exposes it unconditionally, so we send the
/// selector only when the runtime actually responds to it.
fn is_ios_app_on_vision(process: &NSProcessInfo) -> bool {
    use objc2::runtime::{AnyObject, Sel};
    use objc2::{msg_send, sel};

    let obj: &AnyObject = process.as_ref();
    let selector: Sel = sel!(isiOSAppOnVision);
    // SAFETY: `respondsToSelector:` is defined on every `NSObject`; we only send
    // `isiOSAppOnVision` when the receiver reports it responds to it.
    unsafe {
        let responds: bool = msg_send![obj, respondsToSelector: selector];
        if responds {
            msg_send![obj, isiOSAppOnVision]
        } else {
            false
        }
    }
}

/// Fills an [`IosUtsname`] from the POSIX `uname(2)` call. Any field that can't
/// be read stays empty.
fn read_utsname() -> IosUtsname {
    // SAFETY: `uname` fills a caller-provided `utsname`; we zero it first and
    // read its NUL-terminated fields only on success.
    let mut raw: libc::utsname = unsafe { std::mem::zeroed() };
    if unsafe { libc::uname(&mut raw) } != 0 {
        return IosUtsname::default();
    }
    IosUtsname {
        sysname: c_char_array_to_string(&raw.sysname),
        nodename: c_char_array_to_string(&raw.nodename),
        release: c_char_array_to_string(&raw.release),
        version: c_char_array_to_string(&raw.version),
        machine: c_char_array_to_string(&raw.machine),
    }
}

/// Converts a fixed-size NUL-terminated `c_char` array (a `utsname` field) to a
/// `String`, stopping at the first NUL.
fn c_char_array_to_string(bytes: &[libc::c_char]) -> String {
    // SAFETY: `utsname` fields are NUL-terminated C strings within the array.
    unsafe { CStr::from_ptr(bytes.as_ptr()) }
        .to_string_lossy()
        .into_owned()
}

/// Available memory in megabytes, via Mach `host_statistics(HOST_VM_INFO)`.
/// Returns `None` if the statistics can't be read (the reference returns `-1`).
// `libc::mach_host_self` is deprecated in favour of the `mach2` crate, but it's
// still the entry point `libc` exposes and we don't pull in `mach2`.
#[allow(deprecated)]
fn available_ram_in_mb() -> Option<i64> {
    // SAFETY: standard Mach host-statistics call. We size `count` to the
    // number of `integer_t`s in `vm_statistics_data_t` and pass a matching
    // buffer, exactly as the reference C code does.
    unsafe {
        let host = libc::mach_host_self();
        let mut vm_stat: libc::vm_statistics_data_t = std::mem::zeroed();
        let mut count = (std::mem::size_of::<libc::vm_statistics_data_t>()
            / std::mem::size_of::<libc::integer_t>())
            as libc::mach_msg_type_number_t;

        let kr = libc::host_statistics(
            host,
            libc::HOST_VM_INFO,
            &mut vm_stat as *mut _ as libc::host_info_t,
            &mut count,
        );
        if kr != libc::KERN_SUCCESS {
            return None;
        }

        let page_size = libc::sysconf(libc::_SC_PAGESIZE);
        if page_size <= 0 {
            return None;
        }
        let free_bytes = vm_stat.free_count as i64 * page_size;
        Some(free_bytes / 1_048_576)
    }
}

/// Free and total bytes of the home directory's filesystem, via `statfs`.
/// Each is `None` if the call fails (the reference reports `-1`).
fn disk_sizes() -> (Option<i64>, Option<i64>) {
    let home = NSHomeDirectory().to_string();
    let Ok(c_home) = std::ffi::CString::new(home) else {
        return (None, None);
    };

    // SAFETY: `c_home` is a valid NUL-terminated path; `statfs` fills `fs`.
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statfs(c_home.as_ptr(), &mut fs) } != 0 {
        return (None, None);
    }

    let block_size = fs.f_bsize as i64;
    let free = fs.f_bfree as i64 * block_size;
    let total = fs.f_blocks as i64 * block_size;
    (Some(free), Some(total))
}
