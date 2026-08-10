//! Windows backend.
//!
//! A port of the reference plugin's `device_info_plus_windows.dart`:
//!
//! * `GetSystemInfo` gives the processor count.
//! * `GetComputerNameExW(ComputerNameDnsFullyQualified)` gives the computer name.
//! * `GetPhysicallyInstalledSystemMemory` gives the installed RAM (KB → MB).
//! * `GetUserNameW` gives the logged-in user.
//! * `RtlGetVersion` (from `ntdll`, via the `Wdk` bindings) fills an
//!   `OSVERSIONINFOEXW` — the reliable version source on modern Windows.
//! * The registry keys `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion` and
//!   `HKLM\SOFTWARE\Microsoft\SQMClient` supply the remaining string / binary /
//!   date fields.
//!
//! Following the reference, missing registry values are reported as empty
//! strings / zero rather than as errors; only outright API failures that leave
//! us with nothing return [`Error::Platform`].

use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::Registry::{
    HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
};
use windows::Win32::System::SystemInformation::{
    ComputerNameDnsFullyQualified, GetComputerNameExW, GetPhysicallyInstalledSystemMemory,
    GetSystemInfo, OSVERSIONINFOEXW, OSVERSIONINFOW, SYSTEM_INFO,
};
use windows::Win32::System::WindowsProgramming::GetUserNameW;
use windows::core::PWSTR;

use crate::{DeviceInfo, Result, WindowsDeviceInfo};

const CURRENT_VERSION_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
const SQM_CLIENT_KEY: &str = r"SOFTWARE\Microsoft\SQMClient";

pub(crate) fn device_info() -> Result<DeviceInfo> {
    // SAFETY: `GetSystemInfo` fills a caller-provided, zeroed `SYSTEM_INFO`.
    let mut system_info = SYSTEM_INFO::default();
    unsafe { GetSystemInfo(&mut system_info) };

    let os = os_version_info();

    // The registry `ProductName` still reads "Windows 10" on Windows 11; the
    // reference patches "10" → "11" once the build number crosses 22000.
    let mut product_name = reg_string(CURRENT_VERSION_KEY, "ProductName");
    if os.dwBuildNumber >= 22000 {
        product_name = product_name.replace("10", "11");
    }

    // `InstallDate` is stored as Unix seconds; the model carries milliseconds.
    let install_date = reg_dword(CURRENT_VERSION_KEY, "InstallDate")
        .map(|secs| secs as i64 * 1000)
        .unwrap_or(0);

    Ok(DeviceInfo::Windows(WindowsDeviceInfo {
        computer_name: computer_name(),
        number_of_cores: system_info.dwNumberOfProcessors,
        system_memory_in_megabytes: system_memory_in_megabytes(),
        user_name: user_name(),
        major_version: os.dwMajorVersion,
        minor_version: os.dwMinorVersion,
        build_number: os.dwBuildNumber,
        platform_id: os.dwPlatformId,
        csd_version: utf16_to_string(&os.szCSDVersion),
        service_pack_major: os.wServicePackMajor,
        service_pack_minor: os.wServicePackMinor,
        suit_mask: os.wSuiteMask,
        product_type: os.wProductType,
        // The reference hard-codes `reserved: 0` (the DDK field is unused).
        reserved: 0,
        build_lab: reg_string(CURRENT_VERSION_KEY, "BuildLab"),
        build_lab_ex: reg_string(CURRENT_VERSION_KEY, "BuildLabEx"),
        digital_product_id: reg_binary(CURRENT_VERSION_KEY, "DigitalProductId"),
        display_version: reg_string(CURRENT_VERSION_KEY, "DisplayVersion"),
        edition_id: reg_string(CURRENT_VERSION_KEY, "EditionID"),
        install_date,
        product_id: reg_string(CURRENT_VERSION_KEY, "ProductID"),
        product_name,
        registered_owner: reg_string(CURRENT_VERSION_KEY, "RegisteredOwner"),
        release_id: reg_string(CURRENT_VERSION_KEY, "ReleaseId"),
        device_id: reg_string(SQM_CLIENT_KEY, "MachineId"),
    }))
}

/// Reads the OS version via `RtlGetVersion` into an `OSVERSIONINFOEXW`. The
/// extended struct is filled when `dwOSVersionInfoSize` reports the EX size.
fn os_version_info() -> OSVERSIONINFOEXW {
    let mut info = OSVERSIONINFOEXW {
        dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOEXW>() as u32,
        ..Default::default()
    };
    // SAFETY: `RtlGetVersion` fills the version struct pointed to. It takes an
    // `OSVERSIONINFOW*`; passing the extended struct (with its size set) is the
    // documented way to also receive the service-pack / suite / product fields.
    unsafe {
        let _ = RtlGetVersion(&mut info as *mut OSVERSIONINFOEXW as *mut OSVERSIONINFOW);
    }
    info
}

/// The fully-qualified DNS computer name, or an empty string on failure.
fn computer_name() -> String {
    // First call with a null buffer to learn the required length.
    let mut size: u32 = 0;
    // SAFETY: passing `None` for the buffer asks only for the size in `size`.
    unsafe {
        let _ = GetComputerNameExW(ComputerNameDnsFullyQualified, None, &mut size);
    }
    if size == 0 {
        return String::new();
    }

    let mut buffer = vec![0u16; size as usize];
    // SAFETY: `buffer` holds `size` UTF-16 code units; the call writes the name
    // and updates `size` with the length (excluding the terminating NUL).
    let ok = unsafe {
        GetComputerNameExW(
            ComputerNameDnsFullyQualified,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut size,
        )
    };
    if ok.is_err() {
        return String::new();
    }
    String::from_utf16_lossy(&buffer[..size as usize])
}

/// The logged-in user name, or an empty string on failure.
fn user_name() -> String {
    // `UNLEN` (from Lmcons.h) is 256; allow room for the terminating NUL.
    const MAX_LEN: u32 = MAX_PATH; // 260, comfortably above UNLEN + 1
    let mut buffer = vec![0u16; MAX_LEN as usize];
    let mut size: u32 = MAX_LEN;
    // SAFETY: `buffer` holds `size` UTF-16 code units; `GetUserNameW` writes the
    // NUL-terminated name and updates `size` with the length (including NUL).
    let ok = unsafe { GetUserNameW(Some(PWSTR(buffer.as_mut_ptr())), &mut size) };
    if ok.is_err() || size == 0 {
        return String::new();
    }
    // `size` includes the terminating NUL; trim it before decoding.
    let len = (size as usize).saturating_sub(1);
    String::from_utf16_lossy(&buffer[..len])
}

/// Physically installed system memory in megabytes, or 0 on failure.
fn system_memory_in_megabytes() -> u64 {
    let mut kilobytes: u64 = 0;
    // SAFETY: fills the provided `u64` with the installed memory in kilobytes.
    let ok = unsafe { GetPhysicallyInstalledSystemMemory(&mut kilobytes) };
    if ok.is_err() {
        return 0;
    }
    kilobytes / 1024
}

/// Reads a `REG_SZ` value under `HKEY_LOCAL_MACHINE`, or `""` if it's missing.
fn reg_string(subkey: &str, value: &str) -> String {
    let Some(bytes) = reg_value(subkey, value, RRF_RT_REG_SZ.0) else {
        return String::new();
    };
    // The value is a UTF-16 string; reinterpret the byte buffer as `u16`s.
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_ne_bytes([c[0], c[1]]))
        .collect();
    utf16_to_string(&units)
}

/// Reads a `REG_DWORD` value under `HKEY_LOCAL_MACHINE`, if present.
fn reg_dword(subkey: &str, value: &str) -> Option<u32> {
    let bytes = reg_value(subkey, value, RRF_RT_REG_DWORD.0)?;
    let arr: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
    Some(u32::from_ne_bytes(arr))
}

/// Reads a `REG_BINARY` value under `HKEY_LOCAL_MACHINE`, or an empty vec.
fn reg_binary(subkey: &str, value: &str) -> Vec<u8> {
    reg_value(subkey, value, RRF_RT_REG_BINARY.0).unwrap_or_default()
}

/// Reads a registry value's raw bytes with `RegGetValueW`, restricting the
/// accepted type via `flags`. Returns `None` if the value is absent or unreadable.
fn reg_value(subkey: &str, value: &str, flags: u32) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::REG_ROUTINE_FLAGS;
    use windows::core::PCWSTR;

    let subkey_w = to_wide(subkey);
    let value_w = to_wide(value);

    // First query the size, then read into a right-sized buffer.
    let mut size: u32 = 0;
    // SAFETY: passing `None` for the data buffer requests only the size.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            REG_ROUTINE_FLAGS(flags),
            None,
            None,
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS || size == 0 {
        return None;
    }

    let mut buffer = vec![0u8; size as usize];
    // SAFETY: `buffer` holds `size` bytes; the call writes at most that many and
    // updates `size` with the amount actually written.
    let rc = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(subkey_w.as_ptr()),
            PCWSTR(value_w.as_ptr()),
            REG_ROUTINE_FLAGS(flags),
            None,
            Some(buffer.as_mut_ptr() as *mut core::ffi::c_void),
            Some(&mut size),
        )
    };
    if rc != ERROR_SUCCESS {
        return None;
    }
    buffer.truncate(size as usize);
    Some(buffer)
}

/// Encodes a Rust string as a NUL-terminated UTF-16 buffer for Win32 `W` APIs.
fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Decodes a UTF-16 buffer to a `String`, stopping at the first NUL.
fn utf16_to_string(units: &[u16]) -> String {
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    String::from_utf16_lossy(&units[..end])
}
