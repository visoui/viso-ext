//! Linux backend.
//!
//! A port of the reference plugin's `device_info_plus_linux.dart`: everything
//! comes from parsing a few well-known files, so there are no external
//! dependencies here.
//!
//! * `/etc/os-release` (falling back to `/usr/lib/os-release`) and
//!   `/etc/lsb-release` are parsed as `key=value` pairs.
//! * `/etc/machine-id` provides the machine ID.
//!
//! Missing files and missing keys are tolerated: fields fall back to the same
//! defaults the reference plugin uses (`"Linux"` / `"linux"`), or to `None`.

use crate::{DeviceInfo, LinuxDeviceInfo, Result};

pub(crate) fn device_info() -> Result<DeviceInfo> {
    let os = read_key_values("/etc/os-release")
        .or_else(|| read_key_values("/usr/lib/os-release"))
        .unwrap_or_default();
    let lsb = read_key_values("/etc/lsb-release").unwrap_or_default();
    let machine_id = read_trimmed("/etc/machine-id");

    Ok(DeviceInfo::Linux(build_info(&os, &lsb, machine_id)))
}

/// Assembles a [`LinuxDeviceInfo`] from parsed os-release / lsb-release maps and
/// the machine ID, applying the reference plugin's key preferences and defaults.
fn build_info(os: &KeyValues, lsb: &KeyValues, machine_id: Option<String>) -> LinuxDeviceInfo {
    LinuxDeviceInfo {
        name: os.get("NAME").unwrap_or_else(|| "Linux".to_string()),
        version: os.get("VERSION").or_else(|| lsb.get("LSB_VERSION")),
        id: os
            .get("ID")
            .or_else(|| lsb.get("DISTRIB_ID"))
            .unwrap_or_else(|| "linux".to_string()),
        id_like: os
            .get("ID_LIKE")
            .map(|v| v.split(' ').map(str::to_string).collect()),
        version_codename: os
            .get("VERSION_CODENAME")
            .or_else(|| lsb.get("DISTRIB_CODENAME")),
        version_id: os.get("VERSION_ID").or_else(|| lsb.get("DISTRIB_RELEASE")),
        pretty_name: os
            .get("PRETTY_NAME")
            .or_else(|| lsb.get("DISTRIB_DESCRIPTION"))
            .unwrap_or_else(|| "Linux".to_string()),
        build_id: os.get("BUILD_ID"),
        variant: os.get("VARIANT"),
        variant_id: os.get("VARIANT_ID"),
        machine_id,
    }
}

/// A parsed `key=value` file. Only entries with exactly one `=` carry a value;
/// this matches the reference plugin, which maps any other line to a null value
/// (and which we simply drop, since a null-valued key is never looked up).
#[derive(Debug, Default)]
struct KeyValues(std::collections::HashMap<String, String>);

impl KeyValues {
    fn get(&self, key: &str) -> Option<String> {
        self.0.get(key).cloned()
    }
}

/// Reads and parses a `key=value` file, returning `None` if it can't be read.
fn read_key_values(path: &str) -> Option<KeyValues> {
    std::fs::read_to_string(path).ok().map(|s| parse_key_values(&s))
}

/// Parses `key=value` lines. A line is only stored when splitting on `=` yields
/// exactly two parts; the value has a single pair of surrounding double quotes
/// stripped. This mirrors `toKeyValues` / `unquote` in the reference plugin.
fn parse_key_values(contents: &str) -> KeyValues {
    let mut map = std::collections::HashMap::new();
    for line in contents.lines() {
        let parts: Vec<&str> = line.split('=').collect();
        if parts.len() != 2 {
            continue;
        }
        map.insert(parts[0].to_string(), unquote(parts[1]).to_string());
    }
    KeyValues(map)
}

/// Strips a single leading and a single trailing double-quote, each
/// independently if present (single quotes are left untouched, matching the
/// reference plugin's `unquote`).
fn unquote(value: &str) -> &str {
    let value = value.strip_prefix('"').unwrap_or(value);
    value.strip_suffix('"').unwrap_or(value)
}

/// Reads a file and trims surrounding whitespace, returning `None` on any error.
fn read_trimmed(path: &str) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_unquoted_values() {
        let kv = parse_key_values(
            "NAME=\"Ubuntu\"\nID=ubuntu\nVERSION_ID=\"22.04\"\nPRETTY_NAME=\"Ubuntu 22.04.3 LTS\"\n",
        );
        assert_eq!(kv.get("NAME").as_deref(), Some("Ubuntu"));
        assert_eq!(kv.get("ID").as_deref(), Some("ubuntu"));
        assert_eq!(kv.get("VERSION_ID").as_deref(), Some("22.04"));
        assert_eq!(kv.get("PRETTY_NAME").as_deref(), Some("Ubuntu 22.04.3 LTS"));
    }

    #[test]
    fn skips_lines_without_exactly_one_equals() {
        // Blank line, comment, and a value containing `=` all yield no usable entry.
        let kv = parse_key_values("\n# a comment\nHOME_URL=https://example.com/?a=b\nID=fedora\n");
        assert_eq!(kv.get("ID").as_deref(), Some("fedora"));
        assert_eq!(kv.get("HOME_URL"), None);
        assert_eq!(kv.get("# a comment"), None);
    }

    #[test]
    fn build_info_applies_defaults_when_empty() {
        let info = build_info(&KeyValues::default(), &KeyValues::default(), None);
        assert_eq!(info.name, "Linux");
        assert_eq!(info.id, "linux");
        assert_eq!(info.pretty_name, "Linux");
        assert_eq!(info.version, None);
        assert_eq!(info.id_like, None);
        assert_eq!(info.machine_id, None);
    }

    #[test]
    fn build_info_prefers_os_release_then_lsb() {
        let mut os = std::collections::HashMap::new();
        os.insert("NAME".to_string(), "Debian GNU/Linux".to_string());
        os.insert("ID".to_string(), "debian".to_string());
        os.insert("ID_LIKE".to_string(), "ubuntu debian".to_string());
        let os = KeyValues(os);

        let mut lsb = std::collections::HashMap::new();
        lsb.insert("LSB_VERSION".to_string(), "12".to_string());
        lsb.insert("DISTRIB_CODENAME".to_string(), "bookworm".to_string());
        let lsb = KeyValues(lsb);

        let info = build_info(&os, &lsb, Some("abc123".to_string()));
        assert_eq!(info.name, "Debian GNU/Linux");
        assert_eq!(info.id, "debian");
        // VERSION missing from os-release → falls back to LSB_VERSION.
        assert_eq!(info.version.as_deref(), Some("12"));
        // VERSION_CODENAME missing → falls back to DISTRIB_CODENAME.
        assert_eq!(info.version_codename.as_deref(), Some("bookworm"));
        assert_eq!(
            info.id_like,
            Some(vec!["ubuntu".to_string(), "debian".to_string()])
        );
        assert_eq!(info.machine_id.as_deref(), Some("abc123"));
    }
}
