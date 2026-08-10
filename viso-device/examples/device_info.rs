//! Print all device / OS information for the current platform.
//!
//! Run with:
//!
//! ```sh
//! cargo run -p viso-device --example device_info
//! ```
//!
//! Each platform exposes a different set of fields, so the single entry point
//! [`viso_device::device_info`] returns a [`DeviceInfo`] variant that we `match`
//! to print the platform-specific details.

use viso_device::{DeviceInfo, Result};

fn main() -> Result<()> {
    match viso_device::device_info()? {
        DeviceInfo::Android(info) => {
            println!("平台: Android");
            println!("制造商: {}", info.manufacturer);
            println!("型号: {}", info.model);
            println!("品牌: {}", info.brand);
            println!("设备名: {}", info.name);
            println!(
                "系统版本: Android {} (API {})",
                info.version.release, info.version.sdk_int
            );
            println!("是否真机: {}", info.is_physical_device);
            println!("物理内存 (MB): {}", info.physical_ram_size);
            println!("可用内存 (MB): {}", info.available_ram_size);
            println!("剩余磁盘 (bytes): {}", info.free_disk_size);
            println!("支持的 ABI: {:?}", info.supported_abis);
        }
        DeviceInfo::Ios(info) => {
            println!("平台: iOS");
            println!("设备名: {}", info.name);
            println!("系统: {} {}", info.system_name, info.system_version);
            println!("型号: {} ({})", info.model_name, info.model);
            println!("是否真机: {}", info.is_physical_device);
            println!("物理内存 (MB): {}", info.physical_ram_size);
            if let Some(avail) = info.available_ram_size {
                println!("可用内存 (MB): {avail}");
            }
            if let Some(id) = &info.identifier_for_vendor {
                println!("厂商标识符: {id}");
            }
            println!("是 Mac 上的 iOS App: {}", info.is_ios_app_on_mac);
            println!(
                "uname: {} {} {}",
                info.utsname.sysname, info.utsname.release, info.utsname.machine
            );
        }
        DeviceInfo::MacOs(info) => {
            println!("平台: macOS");
            println!("计算机名: {}", info.computer_name);
            println!("型号: {} ({})", info.model_name, info.model);
            println!("架构: {}", info.arch);
            println!(
                "系统版本: {} ({}.{}.{})",
                info.os_release, info.major_version, info.minor_version, info.patch_version
            );
            println!("CPU 核心数: {}", info.active_cpus);
            println!("内存 (bytes): {}", info.memory_size);
            if info.cpu_frequency > 0 {
                println!("CPU 频率 (Hz): {}", info.cpu_frequency);
            }
            if let Some(guid) = &info.system_guid {
                println!("系统 GUID: {guid}");
            }
        }
        DeviceInfo::Linux(info) => {
            println!("平台: Linux");
            println!("名称: {}", info.pretty_name);
            println!("ID: {}", info.id);
            if let Some(version) = &info.version {
                println!("版本: {version}");
            }
            if let Some(codename) = &info.version_codename {
                println!("代号: {codename}");
            }
            if let Some(machine_id) = &info.machine_id {
                println!("机器 ID: {machine_id}");
            }
        }
        DeviceInfo::Windows(info) => {
            println!("平台: Windows");
            println!("计算机名: {}", info.computer_name);
            println!("用户名: {}", info.user_name);
            println!("产品名: {}", info.product_name);
            println!("版本 ID: {}", info.display_version);
            println!(
                "系统版本: {}.{}.{}",
                info.major_version, info.minor_version, info.build_number
            );
            println!("CPU 核心数: {}", info.number_of_cores);
            println!("内存 (MB): {}", info.system_memory_in_megabytes);
            println!("设备 ID: {}", info.device_id);
        }
        // `DeviceInfo` is `#[non_exhaustive]`; future platforms fall through here.
        _ => println!("未知平台"),
    }
    Ok(())
}
