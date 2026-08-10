//! Maps an iOS machine identifier (e.g. `"iPhone16,2"`) to its commercial model
//! name (e.g. `"iPhone 15 Pro Max"`).
//!
//! This is a verbatim port of the reference plugin's Objective-C
//! `DeviceIdentifiers.userKnownDeviceModel:`. Unknown identifiers fall back to
//! `"Unknown device"`, exactly as the reference does.

/// Returns the commercial model name for a machine identifier, or
/// `"Unknown device"` if the identifier isn't in the table.
pub(super) fn user_known_device_model(identifier: &str) -> &'static str {
    match identifier {
        "iPhone6,1" => "iPhone 5s",
        "iPhone6,2" => "iPhone 5s",
        "iPhone7,2" => "iPhone 6",
        "iPhone7,1" => "iPhone 6 Plus",
        "iPhone8,1" => "iPhone 6s",
        "iPhone8,2" => "iPhone 6s Plus",
        "iPhone9,1" | "iPhone9,3" => "iPhone 7",
        "iPhone9,2" | "iPhone9,4" => "iPhone 7 Plus",
        "iPhone8,4" => "iPhone SE",
        "iPhone10,1" | "iPhone10,4" => "iPhone 8",
        "iPhone10,2" | "iPhone10,5" => "iPhone 8 Plus",
        "iPhone10,3" | "iPhone10,6" => "iPhone X",
        "iPhone11,2" => "iPhone XS",
        "iPhone11,4" | "iPhone11,6" => "iPhone XS Max",
        "iPhone11,8" => "iPhone XR",
        "iPhone12,1" => "iPhone 11",
        "iPhone12,3" => "iPhone 11 Pro",
        "iPhone12,5" => "iPhone 11 Pro Max",
        "iPhone12,8" => "iPhone SE 2",
        "iPhone13,2" => "iPhone 12",
        "iPhone13,1" => "iPhone 12 Mini",
        "iPhone13,3" => "iPhone 12 Pro",
        "iPhone13,4" => "iPhone 12 Pro Max",
        "iPhone14,5" => "iPhone 13",
        "iPhone14,4" => "iPhone 13 Mini",
        "iPhone14,2" => "iPhone 13 Pro",
        "iPhone14,3" => "iPhone 13 Pro Max",
        "iPhone14,6" => "iPhone SE 3",
        "iPhone14,7" => "iPhone 14",
        "iPhone14,8" => "iPhone 14 Plus",
        "iPhone15,2" => "iPhone 14 Pro",
        "iPhone15,3" => "iPhone 14 Pro Max",
        "iPhone15,4" => "iPhone 15",
        "iPhone15,5" => "iPhone 15 Plus",
        "iPhone16,1" => "iPhone 15 Pro",
        "iPhone16,2" => "iPhone 15 Pro Max",
        "iPhone17,3" => "iPhone 16",
        "iPhone17,4" => "iPhone 16 Plus",
        "iPhone17,1" => "iPhone 16 Pro",
        "iPhone17,2" => "iPhone 16 Pro Max",
        "iPhone17,5" => "iPhone 16e",
        "iPhone18,3" => "iPhone 17",
        "iPhone18,1" => "iPhone 17 Pro",
        "iPhone18,2" => "iPhone 17 Pro Max",
        "iPhone18,4" => "iPhone Air",
        "iPhone18,5" => "iPhone 17e",
        // iPads
        "iPad4,1" | "iPad4,2" | "iPad4,3" => "iPad Air",
        "iPad5,3" | "iPad5,4" => "iPad Air 2",
        "iPad6,11" | "iPad6,12" => "iPad 5",
        "iPad7,5" | "iPad7,6" => "iPad 6",
        "iPad11,3" | "iPad11,4" => "iPad Air 3",
        "iPad7,11" | "iPad7,12" => "iPad 7",
        "iPad11,6" | "iPad11,7" => "iPad 8",
        "iPad12,1" | "iPad12,2" => "iPad 9",
        "iPad13,18" | "iPad13,19" => "iPad 10",
        "iPad13,1" | "iPad13,2" => "iPad Air 4",
        "iPad13,16" | "iPad13,17" => "iPad Air 5",
        "iPad14,8" | "iPad14,9" => "iPad Air 11-Inch M2",
        "iPad14,10" | "iPad14,11" => "iPad Air 13-Inch M2",
        "iPad16,8" | "iPad16,9" => "iPad Air 11-inch (M4)",
        "iPad16,10" | "iPad16,11" => "iPad Air 13-inch (M4)",
        "iPad2,5" | "iPad2,6" | "iPad2,7" => "iPad Mini",
        "iPad4,4" | "iPad4,5" | "iPad4,6" => "iPad Mini 2",
        "iPad4,7" | "iPad4,8" | "iPad4,9" => "iPad Mini 3",
        "iPad5,1" | "iPad5,2" => "iPad Mini 4",
        "iPad11,1" | "iPad11,2" => "iPad Mini 5",
        "iPad14,1" | "iPad14,2" => "iPad Mini 6",
        "iPad6,3" | "iPad6,4" => "iPad Pro 9-Inch",
        "iPad6,7" | "iPad6,8" => "iPad Pro 12-Inch",
        "iPad7,1" | "iPad7,2" => "iPad Pro 12-Inch 2",
        "iPad7,3" | "iPad7,4" => "iPad Pro 10-Inch",
        "iPad8,1" | "iPad8,2" | "iPad8,3" | "iPad8,4" => "iPad Pro 11-Inch",
        "iPad8,5" | "iPad8,6" | "iPad8,7" | "iPad8,8" => "iPad Pro 12-Inch 3",
        "iPad8,9" | "iPad8,10" => "iPad Pro 11-Inch 2",
        "iPad8,11" | "iPad8,12" => "iPad Pro 12-Inch 4",
        "iPad13,4" | "iPad13,5" | "iPad13,6" | "iPad13,7" => "iPad Pro 11-Inch 3",
        "iPad13,8" | "iPad13,9" | "iPad13,10" | "iPad13,11" => "iPad Pro 12-Inch 5",
        "iPad14,3" | "iPad14,4" => "iPad Pro 11-Inch 4",
        "iPad14,5" | "iPad14,6" => "iPad Pro 12-Inch 6",
        "iPad16,3" | "iPad16,4" => "iPad Pro 11-Inch (M4)",
        "iPad16,5" | "iPad16,6" => "iPad Pro 13-Inch (M4)",
        "iPad17,1" | "iPad17,2" => "iPad Pro 11-Inch (M5)",
        "iPad17,3" | "iPad17,4" => "iPad Pro 13-Inch (M5)",
        _ => "Unknown device",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_identifiers_map_to_model_names() {
        assert_eq!(user_known_device_model("iPhone16,2"), "iPhone 15 Pro Max");
        assert_eq!(user_known_device_model("iPhone9,1"), "iPhone 7");
        assert_eq!(user_known_device_model("iPhone9,4"), "iPhone 7 Plus");
        assert_eq!(user_known_device_model("iPad13,7"), "iPad Pro 11-Inch 3");
    }

    #[test]
    fn unknown_identifier_falls_back() {
        assert_eq!(user_known_device_model("iPhone99,9"), "Unknown device");
        assert_eq!(user_known_device_model(""), "Unknown device");
    }
}
