//! URLs as the client builds them: a path joined to the base, a query
//! appended, its values percent-encoded.

use crate::{Error, Result};

/// `path` on `base`: as it is where it names its own scheme, else after
/// the base with one slash between.
pub(crate) fn join(base: Option<&str>, path: &str) -> Result<String> {
    if has_scheme(path) {
        return Ok(path.to_owned());
    }
    let Some(base) = base else {
        return Err(Error::Url(format!(
            "{path:?} has no scheme and the client no base URL"
        )));
    };
    if path.is_empty() {
        return Ok(base.to_owned());
    }
    if path.starts_with('?') {
        return Ok(format!("{base}{path}"));
    }
    Ok(format!(
        "{}/{}",
        base.trim_end_matches('/'),
        path.trim_start_matches('/')
    ))
}

/// Whether `url` starts with a scheme such as `https:`.
pub(crate) fn has_scheme(url: &str) -> bool {
    let Some(colon) = url.find(':') else {
        return false;
    };
    let scheme = &url[..colon];
    scheme
        .chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic())
        && scheme
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.'))
}

/// `url` with `pairs` added to its query, before any fragment.
pub(crate) fn with_query(url: &str, pairs: &[(String, String)]) -> String {
    if pairs.is_empty() {
        return url.to_owned();
    }
    let (head, fragment) = match url.find('#') {
        Some(at) => url.split_at(at),
        None => (url, ""),
    };
    let mut out = String::with_capacity(url.len() + pairs.len() * 16);
    out.push_str(head);
    out.push(if head.contains('?') { '&' } else { '?' });
    out.push_str(&form(pairs));
    out.push_str(fragment);
    out
}

/// `pairs` as a form encodes them: `key=value` joined by `&`.
pub(crate) fn form(pairs: &[(String, String)]) -> String {
    let mut out = String::new();
    for (i, (key, value)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push('&');
        }
        encode(key, &mut out);
        out.push('=');
        encode(value, &mut out);
    }
    out
}

/// `text` percent-encoded but for the unreserved characters.
fn encode(text: &str, out: &mut String) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &byte in text.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push('%');
            out.push(HEX[usize::from(byte >> 4)] as char);
            out.push(HEX[usize::from(byte & 15)] as char);
        }
    }
}

/// `url`'s scheme and authority, which two URLs of one origin share.
#[cfg(any(windows, all(unix, not(target_os = "android"))))]
pub(crate) fn origin(url: &str) -> String {
    let start = url.find("://").map_or(0, |at| at + 3);
    let end = url[start..]
        .find(['/', '?', '#'])
        .map_or(url.len(), |at| start + at);
    url[..end].to_ascii_lowercase()
}

/// `location`, as a redirect names it, resolved against `base`.
#[cfg(any(windows, test))]
pub(crate) fn resolve(base: &str, location: &str) -> String {
    if has_scheme(location) {
        return location.to_owned();
    }
    let scheme_end = base.find("://").map_or(0, |at| at + 3);
    if let Some(rest) = location.strip_prefix("//") {
        return format!("{}{rest}", &base[..scheme_end]);
    }
    let path_start = base[scheme_end..]
        .find(['/', '?', '#'])
        .map_or(base.len(), |at| scheme_end + at);
    let (authority, rest) = base.split_at(path_start);
    let base_path = &rest[..rest.find(['?', '#']).unwrap_or(rest.len())];
    let (path, tail) = match location.find(['?', '#']) {
        Some(at) => location.split_at(at),
        None => (location, ""),
    };
    let merged = if path.starts_with('/') {
        path.to_owned()
    } else if path.is_empty() {
        let query = &rest[base_path.len()..];
        let query = &query[..query.find('#').unwrap_or(query.len())];
        let tail = if tail.starts_with('?') {
            tail.to_owned()
        } else {
            format!("{query}{tail}")
        };
        return format!("{authority}{base_path}{tail}");
    } else {
        let directory = &base_path[..base_path.rfind('/').map_or(0, |at| at + 1)];
        format!(
            "{}{path}",
            if directory.is_empty() { "/" } else { directory }
        )
    };
    // The `.` and `..` segments, taken out.
    let mut segments: Vec<&str> = Vec::new();
    let parts: Vec<&str> = merged.split('/').skip(1).collect();
    for (i, segment) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        match *segment {
            "." | ".." => {
                if *segment == ".." {
                    segments.pop();
                }
                if last {
                    segments.push("");
                }
            }
            other => segments.push(other),
        }
    }
    format!("{authority}/{}{tail}", segments.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn a_path_joins_the_base_with_one_slash() {
        let base = Some("https://api.example.com/v1/");
        assert_eq!(
            join(base, "/users").unwrap(),
            "https://api.example.com/v1/users"
        );
        assert_eq!(
            join(base, "users").unwrap(),
            "https://api.example.com/v1/users"
        );
        assert_eq!(join(base, "").unwrap(), "https://api.example.com/v1/");
        assert_eq!(join(None, "http://x/y").unwrap(), "http://x/y");
        assert_eq!(join(base, "wss://x/y").unwrap(), "wss://x/y");
        assert!(matches!(join(None, "/users"), Err(Error::Url(_))));
        assert!(!has_scheme("/a:b") && !has_scheme("1x:y") && has_scheme("mailto:a"));
    }

    #[test]
    fn a_location_resolves_as_a_browser_resolves_it() {
        let base = "http://a/b/c/d;p?q";
        for (location, url) in [
            ("g", "http://a/b/c/g"),
            ("./g", "http://a/b/c/g"),
            ("g/", "http://a/b/c/g/"),
            ("/g", "http://a/g"),
            ("//g", "http://g"),
            ("?y", "http://a/b/c/d;p?y"),
            ("g?y#s", "http://a/b/c/g?y#s"),
            ("#s", "http://a/b/c/d;p?q#s"),
            ("", "http://a/b/c/d;p?q"),
            (".", "http://a/b/c/"),
            ("..", "http://a/b/"),
            ("../g", "http://a/b/g"),
            ("../../../g", "http://a/g"),
            ("/./g", "http://a/g"),
            ("g/../h", "http://a/b/c/h"),
            ("https://x/y", "https://x/y"),
        ] {
            assert_eq!(resolve(base, location), url, "{location:?}");
        }
        assert_eq!(resolve("http://a", "g"), "http://a/g");
    }

    #[cfg(any(windows, all(unix, not(target_os = "android"))))]
    #[test]
    fn an_origin_is_the_scheme_and_the_authority() {
        assert_eq!(origin("HTTPS://Api.X:8443/a?b#c"), "https://api.x:8443");
        assert_eq!(origin("http://x?q"), "http://x");
        assert_ne!(origin("https://x/"), origin("http://x/"));
    }

    #[test]
    fn a_query_is_encoded_and_goes_before_the_fragment() {
        let q = pairs(&[("q", "a b&c"), ("名", "值"), ("t", "~x-_.")]);
        assert_eq!(
            with_query("http://x/s#top", &q),
            "http://x/s?q=a%20b%26c&%E5%90%8D=%E5%80%BC&t=~x-_.#top"
        );
        assert_eq!(
            with_query("http://x/s?a=1", &q[..1]),
            "http://x/s?a=1&q=a%20b%26c"
        );
        assert_eq!(with_query("http://x/s", &[]), "http://x/s");
    }
}
