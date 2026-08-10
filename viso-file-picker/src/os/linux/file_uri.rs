//! The local paths `file://` URIs name.

use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::path::PathBuf;

/// The local path a `file://` URI names, percent-decoded; `None` for any
/// other URI.
pub(super) fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    // An authority, if any, ends where the path begins.
    let path = &rest[rest.find('/')?..];
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let decoded = match (byte, tail) {
            (b'%', [high, low, ..]) => hex(*high).zip(hex(*low)).map(|(h, l)| h << 4 | l),
            _ => None,
        };
        match decoded {
            Some(decoded) => {
                bytes.push(decoded);
                rest = &tail[2..];
            }
            None => {
                bytes.push(byte);
                rest = tail;
            }
        }
    }
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit)
        .to_digit(16)
        .and_then(|d| u8::try_from(d).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_uri_decodes_to_its_path() {
        assert_eq!(
            file_path("file:///home/me/My%20Notes/caf%C3%A9.txt"),
            Some(PathBuf::from("/home/me/My Notes/café.txt"))
        );
        assert_eq!(
            file_path("file://localhost/tmp/a%2"),
            Some(PathBuf::from("/tmp/a%2"))
        );
        assert_eq!(file_path("file://host-only"), None);
        assert_eq!(file_path("https://example.com/a"), None);
    }
}
