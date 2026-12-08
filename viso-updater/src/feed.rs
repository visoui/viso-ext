//! The feed an app checks: one version, its notes, and a package for each
//! target, each signed with the project's key over what it is.

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde_json::Value;

use crate::UpdateError;

/// The feed's `format`.
const FORMAT: &str = "viso-update";

/// A package a feed lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    /// `<os>-<arch>`.
    pub(crate) target: String,
    /// Where it is, relative to the feed or absolute.
    pub(crate) url: String,
    pub(crate) size: u64,
    /// Its SHA-256, in lowercase hex.
    pub(crate) sha256: String,
    /// Ed25519 over what it is, in Base64.
    pub(crate) signature: String,
}

/// A feed, as it was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Feed {
    pub(crate) version: String,
    pub(crate) notes: String,
    pub(crate) entries: Vec<Entry>,
}

impl Feed {
    /// The feed `text` holds.
    pub(crate) fn parse(text: &str) -> Result<Feed, UpdateError> {
        let bad = |why: &str| UpdateError::Feed(why.to_owned());
        let json: Value = serde_json::from_str(text).map_err(|e| bad(&e.to_string()))?;
        let field = |v: &Value, key: &str| {
            v.get(key)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| bad(&format!("`{key}` is missing")))
        };
        if field(&json, "format")? != FORMAT {
            return Err(bad("not a viso-update feed"));
        }
        let entries = json
            .get("packages")
            .and_then(Value::as_array)
            .ok_or_else(|| bad("`packages` is missing"))?
            .iter()
            .map(|p| {
                Ok(Entry {
                    target: field(p, "target")?,
                    url: field(p, "url")?,
                    size: p
                        .get("size")
                        .and_then(Value::as_u64)
                        .ok_or_else(|| bad("`size` is missing"))?,
                    sha256: field(p, "sha256")?,
                    signature: field(p, "signature")?,
                })
            })
            .collect::<Result<_, UpdateError>>()?;
        Ok(Feed {
            version: field(&json, "version")?,
            notes: json
                .get("notes")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            entries,
        })
    }
}

impl Entry {
    /// Whether it is `version`'s, signed by `key`.
    pub(crate) fn verifies(&self, version: &str, key: &VerifyingKey) -> bool {
        let Some(signature) = decode(&self.signature).and_then(|s| <[u8; 64]>::try_from(s).ok())
        else {
            return false;
        };
        let message = format!(
            "viso-update 1\n{version}\n{}\n{}\n{}\n",
            self.target, self.size, self.sha256
        );
        key.verify(message.as_bytes(), &Signature::from_bytes(&signature))
            .is_ok()
    }
}

/// The key a public key in Base64 names.
pub(crate) fn public_key(text: &str) -> Option<VerifyingKey> {
    let bytes: [u8; 32] = decode(text.trim())?.try_into().ok()?;
    VerifyingKey::from_bytes(&bytes).ok()
}

/// The bytes of standard, padded Base64; `None` for anything else.
fn decode(text: &str) -> Option<Vec<u8>> {
    let text = text.as_bytes();
    if !text.len().is_multiple_of(4) {
        return None;
    }
    let value = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for (i, chunk) in text.chunks(4).enumerate() {
        let last = i + 1 == text.len() / 4;
        let pad = chunk.iter().rev().take_while(|&&c| c == b'=').count();
        if pad > 2 || (pad > 0 && !last) {
            return None;
        }
        let mut bits = 0u32;
        for &c in &chunk[..4 - pad] {
            bits = bits << 6 | value(c)?;
        }
        bits <<= 6 * pad as u32;
        let bytes = bits.to_be_bytes();
        out.extend_from_slice(&bytes[1..4 - pad]);
    }
    Some(out)
}

/// The target this program's packages are for: `<os>-<arch>`, as `viso
/// package` names them.
pub(crate) fn target() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// Whether `candidate` is a later version than `current`: their
/// `major.minor.patch` compared by number, a pre-release (`-beta.2`) before
/// its release and compared by part, build metadata (`+…`) ignored.
pub fn is_newer(candidate: &str, current: &str) -> bool {
    compare(candidate, current) == std::cmp::Ordering::Greater
}

fn compare(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    let split = |v: &str| {
        let v = v.trim().trim_start_matches('v');
        let v = v.split('+').next().unwrap_or_default();
        let (core, pre) = v
            .split_once('-')
            .map_or((v, None), |(c, p)| (c, Some(p.to_owned())));
        let mut numbers = [0u64; 3];
        for (n, part) in numbers.iter_mut().zip(core.split('.')) {
            *n = part.parse().unwrap_or(0);
        }
        (numbers, pre)
    };
    let (a_core, a_pre) = split(a);
    let (b_core, b_pre) = split(b);
    a_core.cmp(&b_core).then_with(|| match (a_pre, b_pre) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut a = a.split('.');
            let mut b = b.split('.');
            loop {
                return match (a.next(), b.next()) {
                    (None, None) => Ordering::Equal,
                    (None, Some(_)) => Ordering::Less,
                    (Some(_), None) => Ordering::Greater,
                    (Some(x), Some(y)) => {
                        let order = match (x.parse::<u64>(), y.parse::<u64>()) {
                            (Ok(x), Ok(y)) => x.cmp(&y),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            (Err(_), Err(_)) => x.cmp(y),
                        };
                        if order == Ordering::Equal {
                            continue;
                        }
                        order
                    }
                };
            }
        }
    })
}

/// `url` read against the feed's `base`: as it is when absolute, from the
/// host for `/…`, beside the feed otherwise.
pub(crate) fn resolve(base: &str, url: &str) -> String {
    if url.contains("://") {
        return url.to_owned();
    }
    let base = base.split(['?', '#']).next().unwrap_or_default();
    if let Some(path) = url.strip_prefix('/') {
        let host_end = base
            .find("://")
            .map(|at| at + 3)
            .and_then(|start| base[start..].find('/').map(|end| start + end))
            .unwrap_or(base.len());
        return format!("{}/{path}", &base[..host_end]);
    }
    match base.rfind('/') {
        Some(at) if base[..at].contains("://") || !base.contains("://") => {
            format!("{}/{url}", &base[..at])
        }
        _ => format!("{base}/{url}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_compare_as_releases_do() {
        assert!(is_newer("1.2.0", "1.1.9"));
        assert!(is_newer("1.10.0", "1.9.0"));
        assert!(is_newer("2.0.0", "2.0.0-rc.1"));
        assert!(is_newer("2.0.0-rc.2", "2.0.0-rc.1"));
        assert!(is_newer("2.0.0-rc.1", "2.0.0-beta.9"));
        assert!(is_newer("2.0.0-beta.11", "2.0.0-beta.2"));
        assert!(!is_newer("1.2.0", "1.2.0"));
        assert!(!is_newer("1.2.0+build.5", "1.2.0"));
        assert!(!is_newer("1.1.0", "1.2"));
        assert!(is_newer("v1.3", "1.2.9"));
    }

    #[test]
    fn a_package_s_url_is_read_against_the_feed_s() {
        let feed = "https://example.com/notes/update.json?channel=beta";
        assert_eq!(
            resolve(feed, "notes-1.2.dmg"),
            "https://example.com/notes/notes-1.2.dmg"
        );
        assert_eq!(
            resolve(feed, "/dl/notes.dmg"),
            "https://example.com/dl/notes.dmg"
        );
        assert_eq!(
            resolve(feed, "https://cdn.example.com/a.dmg"),
            "https://cdn.example.com/a.dmg"
        );
        assert_eq!(
            resolve("https://example.com", "a.dmg"),
            "https://example.com/a.dmg"
        );
    }

    #[test]
    fn base64_reads_only_what_it_should() {
        assert_eq!(decode("aGk=").unwrap(), b"hi");
        assert_eq!(decode("aGkh").unwrap(), b"hi!");
        assert_eq!(decode("aA==").unwrap(), b"h");
        assert!(decode("aGk").is_none());
        assert!(decode("a=k=").is_none());
        assert!(decode("aG*=").is_none());
    }
}
