//! Maps a Mac hardware model identifier (e.g. `"MacBookPro18,2"`) to its
//! commercial model name (e.g. `"MacBook Pro (16-inch, 2021)"`).
//!
//! This is a verbatim port of the reference plugin's Swift `getMacModelName`.
//! Unknown identifiers fall back to `"Unknown Model"`, exactly as the reference
//! does. The model list comes from support.apple.com and theapplewiki.com.

/// Returns the commercial model name for a Mac hardware model identifier, or
/// `"Unknown Model"` if the identifier isn't in the table.
pub(super) fn get_mac_model_name(model_number: &str) -> &'static str {
    match model_number {
        // MacBook models (2015 and later)
        "MacBook8,1" => "MacBook (12-inch, 2015)",
        "MacBook9,1" => "MacBook (12-inch, 2016)",
        "MacBook10,1" => "MacBook (12-inch, 2017)",

        // MacBook Air models (2013 and later)
        "MacBookAir6,1" => "MacBook Air (11-inch, 2013)",
        "MacBookAir6,2" => "MacBook Air (13-inch, 2013)",
        "MacBookAir7,1" => "MacBook Air (11-inch, 2015)",
        "MacBookAir7,2" => "MacBook Air (13-inch, 2015-2017)",
        "MacBookAir8,1" => "MacBook Air (13-inch, 2018)",
        "MacBookAir8,2" => "MacBook Air (13-inch, 2019)",
        "MacBookAir9,1" => "MacBook Air (13-inch, 2020)",
        "MacBookAir10,1" => "MacBook Air (13-inch, 2020)",
        "Mac14,2" => "MacBook Air (13-inch, 2022)",
        "Mac14,15" => "MacBook Air (15-inch, 2023)",
        "Mac15,12" => "MacBook Air (13-inch, 2024)",
        "Mac15,13" => "MacBook Air (15-inch, 2024)",
        "Mac16,12" => "MacBook Air (13-inch, 2025)",
        "Mac16,13" => "MacBook Air (15-inch, 2025)",

        // MacBook Pro models (2012 and later)
        "MacBookPro10,1" => "MacBook Pro (15-inch, 2012-2013)",
        "MacBookPro10,2" => "MacBook Pro (13-inch, 2012-2013)",
        "MacBookPro11,1" => "MacBook Pro (13-inch, 2013-2014)",
        "MacBookPro11,2" | "MacBookPro11,3" => "MacBook Pro (15-inch, 2013-2014)",
        "MacBookPro11,4" | "MacBookPro11,5" => "MacBook Pro (15-inch, 2015)",
        "MacBookPro12,1" => "MacBook Pro (13-inch, 2015)",
        "MacBookPro13,1" => "MacBook Pro (13-inch, 2016)",
        "MacBookPro13,2" => "MacBook Pro (13-inch, 2016)",
        "MacBookPro13,3" => "MacBook Pro (15-inch, 2016)",
        "MacBookPro14,1" => "MacBook Pro (13-inch, 2017)",
        "MacBookPro14,2" => "MacBook Pro (13-inch, 2017)",
        "MacBookPro14,3" => "MacBook Pro (15-inch, 2017)",
        "MacBookPro15,1" | "MacBookPro15,3" => "MacBook Pro (15-inch, 2018-2019)",
        "MacBookPro15,2" => "MacBook Pro (13-inch, 2018-2019)",
        "MacBookPro15,4" => "MacBook Pro (13-inch, 2019)",
        "MacBookPro16,1" | "MacBookPro16,4" => "MacBook Pro (16-inch, 2019)",
        "MacBookPro16,2" => "MacBook Pro (13-inch, 2019)",
        "MacBookPro16,3" => "MacBook Pro (13-inch, 2020)",
        "MacBookPro17,1" => "MacBook Pro (13-inch, 2020)",
        "MacBookPro18,1" => "MacBook Pro (14-inch, 2021)",
        "MacBookPro18,2" => "MacBook Pro (16-inch, 2021)",
        "MacBookPro18,3" => "MacBook Pro (16-inch, 2021)",
        "Mac14,5" | "Mac14,9" => "MacBook Pro (14-inch, 2023)",
        "Mac14,6" | "Mac14,10" => "MacBook Pro (14-inch, 2023)",
        "Mac14,7" => "MacBook Pro (13-inch, 2022)",
        "Mac15,3" => "MacBook Pro (14-inch, 2023)",
        "Mac15,6" | "Mac15,8" | "Mac15,10" => "MacBook Pro (14-inch, 2023)",
        "Mac15,7" | "Mac15,9" | "Mac15,11" => "MacBook Pro (16-inch, 2023)",
        "Mac16,1" | "Mac16,6" | "Mac16,8" => "MacBook Pro (14-inch, 2024)",
        "Mac16,5" | "Mac16,7" => "MacBook Pro (16-inch, 2024)",
        "Mac17,2" => "MacBook Pro (14-inch, 2025)",
        "Mac17,3" => "MacBook Air (13-inch, 2026)",
        "Mac17,4" => "MacBook Air (15-inch, 2026)",
        "Mac17,6" | "Mac17,8" => "MacBook Pro (16-inch, 2026)",
        "Mac17,7" | "Mac17,9" => "MacBook Pro (14-inch, 2026)",

        // MacBook Neo
        "Mac17,5" => "MacBook Neo",

        // iMac models (2013 and later)
        "iMac13,1" => "iMac (21.5-inch, 2013)",
        "iMac13,2" => "iMac (27-inch, 2013)",
        "iMac14,1" => "iMac (21.5-inch, 2014)",
        "iMac14,2" => "iMac (27-inch, 2014)",
        "iMac14,4" => "iMac (21.5-inch, 2014)",
        "iMac15,1" => "iMac (27-inch, 2014-2015)",
        "iMac16,1" | "iMac16,2" => "iMac (21.5-inch, 2015)",
        "iMac17,1" => "iMac (27-inch, 2015)",
        "iMac18,1" => "iMac (21.5-inch, 2017)",
        "iMac18,2" => "iMac (21.5-inch, 2017)",
        "iMac18,3" => "iMac (27-inch, 2017)",
        "iMac19,1" => "iMac (27-inch, 2019)",
        "iMac19,2" => "iMac (21.5-inch, 2019)",
        "iMac20,1" | "iMac20,2" => "iMac (27-inch, 2020)",
        "iMac21,1" | "iMac21,2" => "iMac (24-inch, 2021)",
        "Mac15,4" | "Mac15,5" => "iMac (24-inch, 2023)",
        "Mac16,2" | "Mac16,3" => "iMac (24-inch, 2024)",

        // Mac mini models (2012 and later)
        "MacMini6,1" | "MacMini6,2" => "Mac mini (2012)",
        "MacMini7,1" => "Mac mini (2014)",
        "MacMini8,1" => "Mac mini (2018)",
        "MacMini9,1" => "Mac mini (2020)",
        "Mac14,12" => "Mac mini (2023)",
        "Mac14,3" => "Mac mini (2023)",
        "Mac16,11" | "Mac16,10" => "Mac mini (2024)",

        // Mac Pro models (2013 and later)
        "MacPro6,1" => "Mac Pro (Late 2013)",
        "MacPro7,1" => "Mac Pro (2019)",
        "Mac14,8" => "Mac Pro (2023)",

        // iMac Pro
        "iMacPro1,1" => "iMac Pro (2017)",

        // Mac Studio (2022 and newer)
        "Mac13,1" | "Mac13,2" => "Mac Studio (2022)",
        "Mac14,13" | "Mac14,14" => "Mac Studio (2023)",
        "Mac15,14" | "Mac16,9" => "Mac Studio (2025)",

        _ => "Unknown Model",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_identifiers_map_to_model_names() {
        assert_eq!(get_mac_model_name("MacBookPro18,2"), "MacBook Pro (16-inch, 2021)");
        assert_eq!(get_mac_model_name("MacBookPro11,3"), "MacBook Pro (15-inch, 2013-2014)");
        assert_eq!(get_mac_model_name("Mac14,2"), "MacBook Air (13-inch, 2022)");
        assert_eq!(get_mac_model_name("iMacPro1,1"), "iMac Pro (2017)");
    }

    #[test]
    fn unknown_identifier_falls_back() {
        assert_eq!(get_mac_model_name("MacXYZ99,9"), "Unknown Model");
        assert_eq!(get_mac_model_name(""), "Unknown Model");
    }
}
