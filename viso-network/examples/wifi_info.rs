//! Print the connected Wi-Fi network's name, addresses, subnet mask, gateway,
//! and broadcast address.
//!
//! Run with:
//!
//! ```sh
//! cargo run -p viso-network --example wifi_info
//! ```
//!
//! The API is synchronous and one-shot: every getter reads a fresh value and
//! returns `Ok(Some(value))`, or `Ok(None)` when the value can't be determined
//! (not connected to Wi-Fi, or the OS withholds the SSID/BSSID because a
//! required permission/entitlement is missing).

use viso_network::{NetworkInfo, Result};

fn main() -> Result<()> {
    let info = NetworkInfo::new();

    print("Wi-Fi 名称 (SSID)", info.wifi_name());
    print("BSSID (接入点 MAC)", info.wifi_bssid());
    print("IPv4 地址", info.wifi_ip());
    print("IPv6 地址", info.wifi_ipv6());
    print("子网掩码", info.wifi_submask());
    print("网关地址", info.wifi_gateway_ip());
    print("广播地址", info.wifi_broadcast());

    Ok(())
}

/// Prints one labelled field, distinguishing "unavailable" from "call failed".
fn print(label: &str, value: Result<Option<String>>) {
    match value {
        Ok(Some(v)) => println!("{label}：{v}"),
        Ok(None) => println!("{label}：（不可用）"),
        Err(e) => println!("{label}：读取失败 - {e}"),
    }
}
