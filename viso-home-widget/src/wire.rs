//! What passes between the crate and its system half: each call's JSON,
//! and the answer, a kind and its text (JSON when it succeeded).

use std::time::SystemTime;

use serde_json::{Map, Value, json};
use viso_common::{ServiceError, ServiceResult};

use crate::{ActivityState, Content, Dismissal, Timeline};

pub(crate) const OK: i32 = 0;
pub(crate) const UNSUPPORTED: i32 = 1;
pub(crate) const DENIED: i32 = 2;
// Only Android's requests fail before they reach the system's half.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(crate) const FAILED: i32 = 3;

/// The answer of `kind` with `text`, read by `read` when it succeeded.
#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(crate) fn answer<T>(kind: i32, text: &str, read: fn(&Value) -> Option<T>) -> ServiceResult<T> {
    match kind {
        OK => {
            let value: Value = serde_json::from_str(text).unwrap_or(Value::Null);
            read(&value).ok_or_else(|| ServiceError::Failed(format!("unreadable answer: {text}")))
        }
        UNSUPPORTED => Err(ServiceError::Unsupported),
        DENIED => Err(ServiceError::Denied),
        _ => Err(ServiceError::Failed(text.to_owned())),
    }
}

/// The milliseconds from the Unix epoch to `at`, before it negative.
pub(crate) fn millis(at: SystemTime) -> i64 {
    match at.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_millis()).unwrap_or(i64::MAX),
        Err(before) => -i64::try_from(before.duration().as_millis()).unwrap_or(i64::MAX),
    }
}

/// The call that sets the widget `kind`'s timeline: its entries, a
/// picture as base64.
pub(crate) fn timeline(kind: &str, timeline: &Timeline) -> Value {
    let entries: Vec<Value> = timeline
        .entries()
        .iter()
        .map(|(at, content)| entry(*at, content))
        .collect();
    json!({"kind": kind, "entries": entries})
}

fn entry(at: SystemTime, content: &Content) -> Value {
    let mut entry = Map::new();
    entry.insert("at".into(), json!(millis(at)));
    let mut put = |key: &str, value: Option<String>| {
        if let Some(value) = value {
            entry.insert(key.into(), Value::String(value));
        }
    };
    put("title", content.title.clone());
    put("value", content.value.clone());
    put("subtitle", content.subtitle.clone());
    put("image", content.image.as_deref().map(base64));
    put("background", content.background.map(|c| c.to_string()));
    put("foreground", content.foreground.map(|c| c.to_string()));
    put("link", content.link.clone());
    Value::Object(entry)
}

/// A Live Activity's state, as its call carries it.
pub(crate) fn state(state: &ActivityState) -> Value {
    let mut out = Map::new();
    out.insert("title".into(), Value::String(state.title.clone()));
    let mut put = |key: &str, value: Option<Value>| {
        if let Some(value) = value {
            out.insert(key.into(), value);
        }
    };
    put("value", state.value.clone().map(Value::String));
    put("subtitle", state.subtitle.clone().map(Value::String));
    put("progress", state.progress.map(|p| json!(p)));
    put("ends", state.ends.map(|at| json!(millis(at))));
    put("tint", state.tint.map(|c| Value::String(c.to_string())));
    put("link", state.link.clone().map(Value::String));
    Value::Object(out)
}

/// How an ended activity goes, as the call to end it carries it.
pub(crate) fn dismissal(dismissal: Dismissal) -> (&'static str, Option<i64>) {
    match dismissal {
        Dismissal::Default => ("default", None),
        Dismissal::Immediately => ("immediately", None),
        Dismissal::At(at) => ("at", Some(millis(at))),
    }
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(crate) fn unit(_: &Value) -> Option<()> {
    Some(())
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(crate) fn boolean(value: &Value) -> Option<bool> {
    value.as_bool()
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(crate) fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
pub(crate) fn strings(value: &Value) -> Option<Vec<String>> {
    value
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(str::to_owned))
        .collect()
}

/// `bytes` in standard base64, padded.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> shift) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Color;
    use std::time::Duration;

    #[test]
    fn a_timeline_is_written_with_its_pictures_in_base64() {
        let at = SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_123);
        let timeline = Timeline::default().then(
            at,
            Content::new()
                .title("Rain")
                .value("12°")
                .image(b"PNG!x".to_vec())
                .background(Color::rgb(0, 0x80, 0xFF))
                .link("weather://today"),
        );
        let written = super::timeline("viso", &timeline);
        assert_eq!(
            written,
            json!({"kind": "viso", "entries": [{
                "at": 1_700_000_000_123_i64, "title": "Rain", "value": "12°",
                "image": "UE5HIXg=", "background": "#0080FFFF", "link": "weather://today"
            }]})
        );
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(
            millis(SystemTime::UNIX_EPOCH - Duration::from_millis(5)),
            -5
        );
    }

    #[test]
    fn an_activity_s_state_leaves_out_what_it_lacks() {
        let state = ActivityState::new("Out for delivery")
            .progress(1.5)
            .ends(SystemTime::UNIX_EPOCH + Duration::from_secs(60));
        assert_eq!(
            super::state(&state),
            json!({"title": "Out for delivery", "progress": 1.0, "ends": 60_000})
        );
        assert_eq!(dismissal(Dismissal::Immediately), ("immediately", None));
    }
}
