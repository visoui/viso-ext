//! The app's version and the lines and tags a crash's report carries, kept
//! where the system's later report of the crash finds them, on iOS and
//! Android: `.trail-<pid>` beside the reports, a file the app maps into
//! memory. A line kept is a store to memory, and the system writes the
//! file's pages out even when the process dies.
//!
//! The file is a header (the magic, the next line's slot, the lines kept),
//! the version, the tags, then a ring of 50 line slots, each a length and
//! up to 254 bytes.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::KEPT_LINES;

const MAGIC: &[u8; 4] = b"VCT1";
const HEADER: usize = 16;
const VERSION: usize = 64;
const TAGS: usize = 4096;
const LINE: usize = 256;
const SIZE: usize = HEADER + VERSION + TAGS + KEPT_LINES * LINE;
/// How many earlier runs' trails are kept for a report that comes late.
const KEPT_TRAILS: usize = 5;

/// The trail of this run, mapped.
struct Mapped {
    at: *mut u8,
}

// SAFETY: the mapping is the process's for its life, never unmapped; every
// access holds `TRAIL`'s lock.
unsafe impl Send for Mapped {}

static TRAIL: Mutex<Option<Mapped>> = Mutex::new(None);

/// What an earlier run kept.
#[derive(Debug, Default, Clone, PartialEq)]
pub(crate) struct Kept {
    pub(crate) version: String,
    pub(crate) lines: Vec<String>,
    pub(crate) tags: Vec<(String, String)>,
}

fn file(dir: &Path, pid: u32) -> PathBuf {
    dir.join(format!(".trail-{pid}"))
}

/// Starts this run's trail in `dir`, for the app at `version`.
pub(crate) fn open(dir: &Path, version: &str) {
    let mut trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    if trail.is_some() || fs::create_dir_all(dir).is_err() {
        return;
    }
    let Ok(file) = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(file(dir, std::process::id()))
    else {
        return;
    };
    if file.set_len(SIZE as u64).is_err() {
        return;
    }
    let Some(at) = map(&file) else {
        return;
    };
    // SAFETY: `at` maps `SIZE` writable bytes, all zero.
    unsafe {
        std::ptr::copy_nonoverlapping(MAGIC.as_ptr(), at, MAGIC.len());
        let version = &version.as_bytes()[..version.len().min(VERSION - 1)];
        std::ptr::copy_nonoverlapping(version.as_ptr(), at.add(HEADER), version.len());
    }
    *trail = Some(Mapped { at });
}

fn map(file: &File) -> Option<*mut u8> {
    use std::os::fd::AsRawFd;
    // SAFETY: a shared mapping of the file's `SIZE` bytes, which it holds;
    // it outlives the descriptor, which may be closed after.
    let at = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            SIZE,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED,
            file.as_raw_fd(),
            0,
        )
    };
    (at != libc::MAP_FAILED).then_some(at.cast())
}

/// Keeps `line`, the oldest giving way once 50 are kept.
pub(crate) fn line(line: &str) {
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(trail) = trail.as_ref() else {
        return;
    };
    // SAFETY: every offset is inside the `SIZE` bytes mapped; the lock
    // keeps other writers out.
    unsafe {
        let next = read_u32(trail.at.add(4)) as usize % KEPT_LINES;
        let count = read_u32(trail.at.add(8));
        let slot = trail.at.add(HEADER + VERSION + TAGS + next * LINE);
        let bytes = clip(line, LINE - 2);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), slot.add(2), bytes.len());
        write_u16(slot, bytes.len() as u16);
        write_u32(trail.at.add(4), ((next + 1) % KEPT_LINES) as u32);
        write_u32(trail.at.add(8), count.saturating_add(1));
    }
}

/// Keeps `tags`, in the place of those kept before.
pub(crate) fn tags(tags: &[(String, String)]) {
    let trail = TRAIL.lock().unwrap_or_else(|e| e.into_inner());
    let Some(trail) = trail.as_ref() else {
        return;
    };
    let mut text = String::new();
    for (key, value) in tags {
        text.push_str(key);
        text.push('\0');
        text.push_str(value);
        text.push('\0');
    }
    let bytes = clip(&text, TAGS - 2);
    // SAFETY: as in `line`.
    unsafe {
        let at = trail.at.add(HEADER + VERSION);
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), at.add(2), bytes.len());
        write_u16(at, bytes.len() as u16);
    }
}

/// `text`'s first bytes, at most `max`, ending on a character's end.
fn clip(text: &str, max: usize) -> &[u8] {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text.as_bytes()[..end]
}

/// # Safety
///
/// `at` is valid for reading 4 bytes.
unsafe fn read_u32(at: *const u8) -> u32 {
    // SAFETY: the caller's contract.
    u32::from_le_bytes(unsafe { std::ptr::read_unaligned(at.cast::<[u8; 4]>()) })
}

/// # Safety
///
/// `at` is valid for writing 4 bytes.
unsafe fn write_u32(at: *mut u8, value: u32) {
    // SAFETY: the caller's contract.
    unsafe { std::ptr::write_unaligned(at.cast::<[u8; 4]>(), value.to_le_bytes()) }
}

/// # Safety
///
/// `at` is valid for writing 2 bytes.
unsafe fn write_u16(at: *mut u8, value: u16) {
    // SAFETY: the caller's contract.
    unsafe { std::ptr::write_unaligned(at.cast::<[u8; 2]>(), value.to_le_bytes()) }
}

/// What the trail `bytes` kept, if it is one.
fn parse(bytes: &[u8]) -> Option<Kept> {
    if bytes.len() < SIZE || &bytes[..4] != MAGIC {
        return None;
    }
    let word = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap_or_default());
    let short = |at: usize| usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    let text = |at: usize, max: usize| {
        let len = short(at).min(max - 2);
        String::from_utf8_lossy(&bytes[at + 2..at + 2 + len]).into_owned()
    };
    let version = &bytes[HEADER..HEADER + VERSION];
    let end = version.iter().position(|&b| b == 0).unwrap_or(VERSION);
    let version = String::from_utf8_lossy(&version[..end]).into_owned();
    let tags = text(HEADER + VERSION, TAGS);
    let mut fields = tags.split('\0');
    let mut tags = Vec::new();
    while let (Some(key), Some(value)) = (fields.next(), fields.next()) {
        tags.push((key.to_owned(), value.to_owned()));
    }
    let next = word(4) as usize % KEPT_LINES;
    let count = (word(8) as usize).min(KEPT_LINES);
    let lines = (0..count)
        .map(|i| (next + KEPT_LINES - count + i) % KEPT_LINES)
        .map(|slot| text(HEADER + VERSION + TAGS + slot * LINE, LINE))
        .collect();
    Some(Kept {
        version,
        lines,
        tags,
    })
}

/// What the run of process `pid` kept in `dir`.
pub(crate) fn of(dir: &Path, pid: u32) -> Option<Kept> {
    parse(&fs::read(file(dir, pid)).ok()?)
}

/// What the latest earlier run kept in `dir`: for a report that does not
/// say which process it was of.
#[cfg(target_os = "ios")]
pub(crate) fn latest(dir: &Path) -> Option<Kept> {
    let own = file(dir, std::process::id());
    let newest = trails(dir).into_iter().find(|(path, _)| *path != own)?;
    parse(&fs::read(newest.0).ok()?)
}

/// The trails in `dir`, newest first.
fn trails(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut trails: Vec<_> = read
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(".trail-"))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect();
    trails.sort_by_key(|t| std::cmp::Reverse(t.1));
    trails
}

/// Keeps the trails of the latest earlier runs, and this run's.
pub(crate) fn sweep(dir: &Path) {
    let own = file(dir, std::process::id());
    for (path, _) in trails(dir)
        .into_iter()
        .filter(|(path, _)| *path != own)
        .skip(KEPT_TRAILS)
    {
        let _ = fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_trail_reads_back_its_newest_lines_and_tags() {
        let dir = std::env::temp_dir().join(format!("viso-crash-trail-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        open(&dir, "2.1.0");
        for n in 0..60 {
            line(&format!("line {n}"));
        }
        line(&"é".repeat(200));
        tags(&[
            ("screen".into(), "home".into()),
            ("user".into(), "7".into()),
        ]);
        let kept = of(&dir, std::process::id()).unwrap();
        assert_eq!(kept.version, "2.1.0");
        assert_eq!(kept.lines.len(), KEPT_LINES);
        assert_eq!(kept.lines[0], "line 11");
        assert_eq!(kept.lines[KEPT_LINES - 2], "line 59");
        // Clipped to its slot, on a character's end.
        assert_eq!(kept.lines[KEPT_LINES - 1], "é".repeat(127));
        assert_eq!(
            kept.tags,
            [
                ("screen".to_owned(), "home".to_owned()),
                ("user".to_owned(), "7".to_owned())
            ]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_latest_earlier_trails_are_kept() {
        let dir = std::env::temp_dir().join(format!("viso-crash-trails-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let base = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
        for pid in 1..=7u64 {
            let file = File::create(file(&dir, pid as u32)).unwrap();
            file.set_modified(base + std::time::Duration::from_secs(pid))
                .unwrap();
        }
        sweep(&dir);
        let mut left: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [".trail-3", ".trail-4", ".trail-5", ".trail-6", ".trail-7"]
        );
        fs::remove_dir_all(&dir).unwrap();
    }
}
