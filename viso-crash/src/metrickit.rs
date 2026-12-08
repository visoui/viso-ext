//! MetricKit's diagnostics of the crashes and hangs of an Apple app, read
//! for their reports.

use serde_json::Value;

use crate::report::CrashKind;

/// A crash or a hang MetricKit tells of.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Diagnostic {
    pub(crate) kind: CrashKind,
    pub(crate) message: String,
    pub(crate) backtrace: String,
    pub(crate) version: Option<String>,
    /// The process it was of, on iOS 17 and later.
    pub(crate) pid: Option<u32>,
    pub(crate) signal: Option<i32>,
    /// The diagnostic as MetricKit gave it, as JSON.
    pub(crate) json: Vec<u8>,
}

/// The crashes and hangs of the MetricKit diagnostic payload `json`.
pub(crate) fn read(json: &[u8]) -> Vec<Diagnostic> {
    let Ok(payload) = serde_json::from_slice::<Value>(json) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for (key, kind) in [
        ("crashDiagnostics", CrashKind::Native),
        ("hangDiagnostics", CrashKind::Hang),
    ] {
        for diagnostic in payload
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
        {
            found.push(read_diagnostic(diagnostic, kind));
        }
    }
    found
}

fn read_diagnostic(diagnostic: &Value, mut kind: CrashKind) -> Diagnostic {
    let meta = &diagnostic["diagnosticMetaData"];
    let text = |key: &str| {
        meta.get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
    };
    let signal = meta
        .get("signal")
        .and_then(Value::as_i64)
        .and_then(|s| i32::try_from(s).ok());
    let message = if kind == CrashKind::Hang {
        match text("hangDuration") {
            Some(duration) => format!("hang of {duration}"),
            None => "hang".to_owned(),
        }
    } else if let Some(objc) = meta
        .get("objectiveCexceptionReason")
        .filter(|v| v.is_object())
    {
        kind = CrashKind::Exception;
        let field = |key: &str| {
            objc.get(key)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        };
        let name = field("exceptionName")
            .or(field("exceptionType"))
            .unwrap_or("NSException");
        match field("composedMessage") {
            Some(message) => format!("{name}: {message}"),
            None => name.to_owned(),
        }
    } else {
        let exception = meta
            .get("exceptionType")
            .and_then(Value::as_i64)
            .map(crate::names::mach_exception);
        let signal_name = signal.map(crate::names::signal);
        let mut message = match (exception, signal_name) {
            (Some(exception), Some(signal)) => format!("{exception} ({signal})"),
            (Some(named), None) | (None, Some(named)) => named,
            (None, None) => "crashed".to_owned(),
        };
        if let Some(reason) = text("terminationReason") {
            message.push_str(&format!(": {reason}"));
        }
        message
    };
    Diagnostic {
        kind,
        message,
        backtrace: call_stacks(&diagnostic["callStackTree"]),
        version: text("appVersion").map(str::to_owned),
        pid: meta
            .get("pid")
            .and_then(Value::as_u64)
            .and_then(|p| u32::try_from(p).ok()),
        signal,
        json: serde_json::to_vec(diagnostic).unwrap_or_default(),
    }
}

/// A MetricKit call stack tree as an Apple crash report's threads: the
/// attributed thread first, each frame its binary, its address, and its
/// binary's load address plus the offset, then the binaries' UUIDs, which
/// pick the dSYM that symbolicates them.
fn call_stacks(tree: &Value) -> String {
    let stacks = tree
        .get("callStacks")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut ordered: Vec<(usize, &Value)> = stacks.iter().enumerate().collect();
    ordered.sort_by_key(|(_, s)| !s["threadAttributed"].as_bool().unwrap_or(false));
    let mut out = Vec::new();
    let mut images: Vec<(u64, String, String)> = Vec::new();
    for (index, stack) in ordered {
        let attributed = stack["threadAttributed"].as_bool().unwrap_or(false);
        out.push(format!(
            "Thread {index}{}:",
            if attributed { " Crashed" } else { "" }
        ));
        let mut number = 0;
        for root in stack["callStackRootFrames"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let mut frame = Some(root);
            while let Some(f) = frame {
                let binary = f["binaryName"].as_str().unwrap_or("???");
                let address = f["address"].as_u64().unwrap_or(0);
                let offset = f["offsetIntoBinaryTextSegment"].as_u64().unwrap_or(0);
                let load = address.saturating_sub(offset);
                out.push(format!(
                    "{number:<4}{binary:<32}{address:#018x} {load:#x} + {offset}"
                ));
                if let Some(uuid) = f["binaryUUID"].as_str()
                    && !images.iter().any(|(_, _, u)| u == uuid)
                {
                    images.push((load, binary.to_owned(), uuid.to_owned()));
                }
                number += 1;
                frame = f["subFrames"].as_array().and_then(|s| s.first());
            }
        }
        out.push(String::new());
    }
    if !images.is_empty() {
        out.push("Binary Images:".to_owned());
        images.sort();
        for (load, binary, uuid) in images {
            out.push(format!("{load:#18x} {binary} <{uuid}>"));
        }
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metrickit_crashes_and_hangs_are_read() {
        let payload = serde_json::json!({
            "crashDiagnostics": [{
                "version": "1.0.0",
                "callStackTree": {
                    "callStackPerThread": true,
                    "callStacks": [
                        {"threadAttributed": false, "callStackRootFrames": [
                            {"binaryName": "libsystem_kernel.dylib", "binaryUUID": "K", "address": 7000, "offsetIntoBinaryTextSegment": 1000}
                        ]},
                        {"threadAttributed": true, "callStackRootFrames": [
                            {"binaryName": "Notes", "binaryUUID": "N", "address": 4_300_000_100u64, "offsetIntoBinaryTextSegment": 100,
                             "subFrames": [{"binaryName": "Notes", "binaryUUID": "N", "address": 4_300_000_050u64, "offsetIntoBinaryTextSegment": 50}]}
                        ]}
                    ]
                },
                "diagnosticMetaData": {
                    "appVersion": "2.0", "exceptionType": 1, "signal": 11, "pid": 812,
                    "terminationReason": "Namespace SIGNAL, Code 0xb"
                }
            }, {
                "callStackTree": {"callStacks": []},
                "diagnosticMetaData": {"objectiveCexceptionReason": {
                    "exceptionName": "NSInvalidArgumentException", "composedMessage": "unrecognized selector"
                }, "signal": 6}
            }],
            "hangDiagnostics": [{
                "callStackTree": {"callStacks": []},
                "diagnosticMetaData": {"hangDuration": "3.2 sec"}
            }]
        });
        let found = read(payload.to_string().as_bytes());
        assert_eq!(found.len(), 3);
        let crash = &found[0];
        assert_eq!(crash.kind, CrashKind::Native);
        let signal = crate::names::signal(11);
        assert_eq!(
            crash.message,
            format!("EXC_BAD_ACCESS ({signal}): Namespace SIGNAL, Code 0xb")
        );
        assert_eq!(
            (crash.pid, crash.version.as_deref()),
            (Some(812), Some("2.0"))
        );
        let lines: Vec<&str> = crash.backtrace.lines().collect();
        assert_eq!(lines[0], "Thread 1 Crashed:");
        assert_eq!(
            lines[1],
            "0   Notes                           0x00000001004ccb64 0x1004ccb00 + 100"
        );
        assert_eq!(lines[3], "");
        assert_eq!(lines[4], "Thread 0:");
        assert!(
            crash
                .backtrace
                .ends_with("Binary Images:\n            0x1770 libsystem_kernel.dylib <K>\n       0x1004ccb00 Notes <N>"),
            "{}",
            crash.backtrace
        );
        assert_eq!(found[1].kind, CrashKind::Exception);
        assert_eq!(
            found[1].message,
            "NSInvalidArgumentException: unrecognized selector"
        );
        assert_eq!(
            (found[2].kind, found[2].message.as_str()),
            (CrashKind::Hang, "hang of 3.2 sec")
        );
    }
}
