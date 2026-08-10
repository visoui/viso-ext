//! A disk cache for tiles fetched over HTTP: one file per URL under the
//! app's cache directory, carrying the validators (`ETag`,
//! `Last-Modified`) and the freshness (`max-age`, `Expires`) the server
//! sent, trimmed oldest-first to a byte budget.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::{Error, Result, run};

const MAGIC: &[u8; 4] = b"VTC1";

/// One cached answer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CacheEntry {
    pub body: Vec<u8>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// When it was stored or last confirmed, in seconds since 1970.
    pub stored_at: u64,
    /// Until when it may be used without asking the server again.
    pub fresh_until: u64,
    /// The server said there is no such tile.
    pub missing: bool,
}

impl CacheEntry {
    pub fn is_fresh(&self, now: u64) -> bool {
        now < self.fresh_until
    }

    fn encode(&self, key: &str) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.body.len() + 64 + key.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&self.stored_at.to_le_bytes());
        out.extend_from_slice(&self.fresh_until.to_le_bytes());
        out.push(u8::from(self.missing));
        for text in [
            Some(key),
            self.etag.as_deref(),
            self.last_modified.as_deref(),
        ] {
            let text = text.unwrap_or("").as_bytes();
            let len = text.len().min(u16::MAX as usize);
            out.extend_from_slice(&(len as u16).to_le_bytes());
            out.extend_from_slice(&text[..len]);
        }
        out.extend_from_slice(&self.body);
        out
    }

    fn decode(bytes: Vec<u8>, key: &str) -> Option<CacheEntry> {
        if bytes.len() < 21 || &bytes[0..4] != MAGIC {
            return None;
        }
        let u64_at = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let mut entry = CacheEntry {
            stored_at: u64_at(4),
            fresh_until: u64_at(12),
            missing: bytes[20] != 0,
            ..CacheEntry::default()
        };
        let mut at = 21;
        let mut texts = Vec::with_capacity(3);
        for _ in 0..3 {
            let len = usize::from(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
            at += 2;
            texts.push(
                std::str::from_utf8(bytes.get(at..at + len)?)
                    .ok()?
                    .to_owned(),
            );
            at += len;
        }
        if texts[0] != key {
            return None;
        }
        entry.etag = Some(texts[1].clone()).filter(|s| !s.is_empty());
        entry.last_modified = Some(texts[2].clone()).filter(|s| !s.is_empty());
        entry.body = bytes[at..].to_vec();
        Some(entry)
    }
}

/// Tiles kept on disk, keyed by URL. Shared through an `Arc`; all methods
/// block on the file system, so sources call them on the crate's I/O
/// threads.
#[derive(Debug)]
pub struct DiskCache {
    dir: PathBuf,
    max_bytes: u64,
    used: AtomicU64,
    trimming: AtomicBool,
}

pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl DiskCache {
    /// A cache in `dir`, holding up to `max_bytes`. Its current size is
    /// counted on the I/O threads.
    pub fn open(dir: impl Into<PathBuf>, max_bytes: u64) -> Result<Arc<DiskCache>> {
        let dir = dir.into();
        fs::create_dir_all(&dir)?;
        let cache = Arc::new(DiskCache {
            dir,
            max_bytes,
            used: AtomicU64::new(0),
            trimming: AtomicBool::new(false),
        });
        let counting = cache.clone();
        run::background(move || {
            if let Ok(files) = counting.files() {
                let used = files.iter().map(|f| f.1).sum();
                counting.used.store(used, Ordering::Relaxed);
                counting.trim_if_needed();
            }
        });
        Ok(cache)
    }

    /// A cache in the app's own cache directory, under `tiles`.
    pub fn for_app(
        qualifier: &str,
        organization: &str,
        application: &str,
        max_bytes: u64,
    ) -> Result<Arc<DiskCache>> {
        let dirs = viso_dir::ProjectDirs::from(qualifier, organization, application)
            .ok_or_else(|| Error::Unsupported("an app cache directory".into()))?;
        DiskCache::open(dirs.cache_dir().join("tiles"), max_bytes)
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Bytes on disk, as last counted.
    pub fn used_bytes(&self) -> u64 {
        self.used.load(Ordering::Relaxed)
    }

    fn path(&self, key: &str) -> PathBuf {
        // FNV-1a over the key; the key itself is stored to tell collisions.
        let mut hash = 0xcbf2_9ce4_8422_2325u64;
        for b in key.bytes() {
            hash = (hash ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
        let name = format!("{hash:016x}");
        self.dir.join(&name[..2]).join(&name[2..])
    }

    /// The entry stored for `key`, if any.
    pub fn get(&self, key: &str) -> Result<Option<CacheEntry>> {
        let path = self.path(key);
        let mut bytes = Vec::new();
        match File::open(&path) {
            Ok(mut file) => {
                file.read_to_end(&mut bytes)?;
                // Reading counts as use, for the oldest-first trim.
                let _ = file.set_modified(SystemTime::now());
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        }
        Ok(CacheEntry::decode(bytes, key))
    }

    /// Stores `entry` for `key`, replacing what was there.
    pub fn put(&self, key: &str, entry: &CacheEntry) -> Result<()> {
        let path = self.path(key);
        let parent = path.parent().expect("cache paths have a parent");
        fs::create_dir_all(parent)?;
        let old = fs::metadata(&path).map_or(0, |m| m.len());
        let bytes = entry.encode(key);
        let temp = path.with_extension("tmp");
        {
            let mut file = File::create(&temp)?;
            file.write_all(&bytes)?;
        }
        fs::rename(&temp, &path)?;
        self.used.fetch_add(bytes.len() as u64, Ordering::Relaxed);
        self.forget(old);
        self.trim_if_needed();
        Ok(())
    }

    pub fn remove(&self, key: &str) -> Result<()> {
        let path = self.path(key);
        if let Ok(meta) = fs::metadata(&path) {
            fs::remove_file(&path)?;
            self.forget(meta.len());
        }
        Ok(())
    }

    fn forget(&self, bytes: u64) {
        let _ = self
            .used
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |u| {
                Some(u.saturating_sub(bytes))
            });
    }

    /// Removes every entry.
    pub fn clear(&self) -> Result<()> {
        for (path, _, _) in self.files()? {
            let _ = fs::remove_file(path);
        }
        self.used.store(0, Ordering::Relaxed);
        Ok(())
    }

    fn files(&self) -> Result<Vec<(PathBuf, u64, SystemTime)>> {
        let mut out = Vec::new();
        for shard in fs::read_dir(&self.dir)? {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for file in fs::read_dir(shard.path())? {
                let file = file?;
                let meta = file.metadata()?;
                if meta.is_file() {
                    out.push((
                        file.path(),
                        meta.len(),
                        meta.modified().unwrap_or(UNIX_EPOCH),
                    ));
                }
            }
        }
        Ok(out)
    }

    /// Over budget, removes the least recently used entries down to 80%
    /// of it.
    fn trim_if_needed(&self) {
        if self.used.load(Ordering::Relaxed) <= self.max_bytes
            || self.trimming.swap(true, Ordering::AcqRel)
        {
            return;
        }
        if let Ok(used) = self.trim(self.max_bytes * 4 / 5) {
            self.used.store(used, Ordering::Relaxed);
        }
        self.trimming.store(false, Ordering::Release);
    }

    fn trim(&self, target: u64) -> Result<u64> {
        let mut files = self.files()?;
        let mut used: u64 = files.iter().map(|f| f.1).sum();
        files.sort_unstable_by_key(|f| f.2);
        for (path, len, _) in files {
            if used <= target {
                break;
            }
            if fs::remove_file(path).is_ok() {
                used -= len;
            }
        }
        Ok(used)
    }
}

/// How long an answer stays fresh, from its headers: `no-store` keeps it
/// out of the cache (`None`); `max-age`, then `Expires`, then a tenth of
/// its age since `Last-Modified`, then `fallback`.
pub(crate) fn freshness(
    cache_control: Option<&str>,
    expires: Option<&str>,
    date: Option<&str>,
    last_modified: Option<&str>,
    now: u64,
    fallback: Duration,
) -> Option<u64> {
    let mut max_age = None;
    if let Some(cc) = cache_control {
        for directive in cc.split(',') {
            let directive = directive.trim().to_ascii_lowercase();
            if directive == "no-store" {
                return None;
            }
            if directive == "no-cache" {
                max_age = Some(0);
            } else if let Some(v) = directive.strip_prefix("max-age=")
                && max_age.is_none()
            {
                max_age = v.trim_matches('"').parse::<u64>().ok();
            }
        }
    }
    if let Some(age) = max_age {
        return Some(now + age);
    }
    let date = date.and_then(parse_http_date).unwrap_or(now);
    if let Some(expires) = expires {
        return Some(match parse_http_date(expires) {
            Some(at) => now + at.saturating_sub(date),
            None => now,
        });
    }
    if let Some(modified) = last_modified.and_then(parse_http_date) {
        let age = date.saturating_sub(modified) / 10;
        return Some(now + age.min(7 * 86_400));
    }
    Some(now + fallback.as_secs())
}

/// Seconds since 1970 of an IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
pub(crate) fn parse_http_date(text: &str) -> Option<u64> {
    let parts: Vec<&str> = text.split_whitespace().collect();
    let [_, day, month, year, time, "GMT"] = parts[..] else {
        return None;
    };
    let day: u64 = day.parse().ok()?;
    let month = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ]
    .iter()
    .position(|m| m.eq_ignore_ascii_case(month))? as u64
        + 1;
    let year: i64 = year.parse().ok()?;
    let hms: Vec<u64> = time
        .split(':')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let [h, m, s] = hms[..] else {
        return None;
    };
    // Days from the civil date, after Howard Hinnant's algorithm.
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe as u64 * 365 + yoe as u64 / 4 - yoe as u64 / 100 + doy;
    let days = era * 146_097 + doe as i64 - 719_468;
    u64::try_from(days)
        .ok()
        .map(|d| d * 86_400 + h * 3600 + m * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_dates_parse() {
        assert_eq!(
            parse_http_date("Sun, 06 Nov 1994 08:49:37 GMT"),
            Some(784_111_777)
        );
        assert_eq!(parse_http_date("Thu, 01 Jan 1970 00:00:00 GMT"), Some(0));
        assert_eq!(parse_http_date("garbage"), None);
    }

    #[test]
    fn freshness_follows_the_headers() {
        let fallback = Duration::from_secs(3600);
        assert_eq!(
            freshness(
                Some("public, max-age=600"),
                None,
                None,
                None,
                1000,
                fallback
            ),
            Some(1600)
        );
        assert_eq!(
            freshness(Some("no-store"), None, None, None, 1000, fallback),
            None
        );
        assert_eq!(
            freshness(Some("no-cache"), None, None, None, 1000, fallback),
            Some(1000)
        );
        assert_eq!(
            freshness(
                None,
                Some("Sun, 06 Nov 1994 09:49:37 GMT"),
                Some("Sun, 06 Nov 1994 08:49:37 GMT"),
                None,
                50,
                fallback
            ),
            Some(3650)
        );
        assert_eq!(freshness(None, None, None, None, 7, fallback), Some(3607));
    }

    #[test]
    fn entries_store_and_trim() {
        let dir = std::env::temp_dir().join(format!("viso-tiles-cache-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let cache = DiskCache::open(&dir, 10_000).unwrap();
        // Let the opening count finish.
        crate::run::block_on(crate::run::blocking(|| Ok(()))).unwrap();
        let entry = CacheEntry {
            body: vec![7; 3000],
            etag: Some("\"abc\"".into()),
            stored_at: 5,
            fresh_until: 10,
            ..CacheEntry::default()
        };
        for i in 0..5 {
            cache.put(&format!("https://t/{i}"), &entry).unwrap();
            std::thread::sleep(Duration::from_millis(15));
        }
        assert!(cache.used_bytes() <= 10_000, "{}", cache.used_bytes());
        assert_eq!(cache.get("https://t/4").unwrap(), Some(entry.clone()));
        assert_eq!(cache.get("https://t/0").unwrap(), None);
        assert!(entry.is_fresh(9) && !entry.is_fresh(10));
        cache.clear().unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }
}
