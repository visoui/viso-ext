//! A report written as the app ends, a panic's or an exception's, which an
//! abort follows: the native crash of that abort is the same end, and is
//! not kept again. In the run, the crash handler hears of it; on iOS and
//! Android, where the system tells of the end at a later launch, a marker
//! `.ended-<pid>` beside the reports does.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// How long after a report an abort is taken for its end.
#[cfg(any(
    target_os = "macos",
    windows,
    target_os = "linux",
    target_os = "ios",
    target_os = "android",
    test
))]
const AFTER: u64 = 10_000;

/// When the last report of this run was written, in milliseconds since
/// 1970: 0 before one is.
static LAST: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// Notes that a report was just written, in `dir`, of an end this run may
/// abort with.
pub(crate) fn reported(dir: &Path) {
    let now = now();
    LAST.store(now, Ordering::Release);
    if cfg!(any(target_os = "ios", target_os = "android")) {
        let marker = dir.join(format!(".ended-{}", std::process::id()));
        let _ = std::fs::write(marker, now.to_string());
    }
}

/// Whether a crash now is the end of a report just written. It only reads
/// the clock and an atomic, as a crash handler may.
#[cfg(any(target_os = "macos", windows, target_os = "linux"))]
pub(crate) fn just_reported() -> bool {
    let last = LAST.load(Ordering::Acquire);
    last != 0 && now().saturating_sub(last) < AFTER
}

/// Whether the end of the process `pid` the system tells of, at `at`
/// milliseconds since 1970 if it says, was a report's in `dir`: its marker
/// is removed then.
#[cfg(any(target_os = "ios", target_os = "android", test))]
pub(crate) fn was_reported(dir: &Path, pid: u32, at: Option<u64>) -> bool {
    let marker = dir.join(format!(".ended-{pid}"));
    let Ok(text) = std::fs::read_to_string(&marker) else {
        return false;
    };
    let written: u64 = text.trim().parse().unwrap_or(0);
    let same = at.is_none_or(|at| at.abs_diff(written) < AFTER);
    if same {
        let _ = std::fs::remove_file(marker);
    }
    same
}

/// Whether an earlier run's report ended it, for an end the system tells
/// of without naming its process: the latest such marker is removed then.
#[cfg(target_os = "ios")]
pub(crate) fn take_latest(dir: &Path) -> bool {
    let own = format!(".ended-{}", std::process::id());
    let Ok(read) = std::fs::read_dir(dir) else {
        return false;
    };
    let latest = read
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.starts_with(".ended-") && name != own
        })
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .max();
    latest.is_some_and(|(_, path)| std::fs::remove_file(path).is_ok())
}

/// Removes the markers of ends no system told of within a week.
pub(crate) fn sweep(dir: &Path) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let week = Duration::from_secs(7 * 24 * 3600);
    for entry in read.flatten() {
        let old = entry.file_name().to_string_lossy().starts_with(".ended-")
            && entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().unwrap_or_default() > week);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_matches_its_process_at_its_time() {
        let dir = std::env::temp_dir().join(format!("viso-crash-ending-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".ended-7"), "1000000").unwrap();
        assert!(!was_reported(&dir, 8, None));
        assert!(!was_reported(&dir, 7, Some(1_000_000 + AFTER)));
        assert!(was_reported(&dir, 7, Some(1_000_500)));
        // Matched once, it is gone.
        assert!(!was_reported(&dir, 7, Some(1_000_500)));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
