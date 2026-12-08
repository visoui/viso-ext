//! A crash as it is kept until sent: `<id>.json`, what is known of it, and
//! `<id>.dmp`, its minidump, when one was written.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

/// The report's `format`.
const FORMAT: &str = "viso-crash";

/// What ended the run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum CrashKind {
    /// A Rust panic.
    Panic,
    /// A signal or an exception: a bad access, an abort, an illegal
    /// instruction.
    Native,
    /// An Objective-C exception no one caught (Apple systems), a Java one
    /// (Android).
    Exception,
}

impl CrashKind {
    pub(crate) fn name(self) -> &'static str {
        match self {
            CrashKind::Panic => "panic",
            CrashKind::Native => "native",
            CrashKind::Exception => "exception",
        }
    }

    fn parse(name: &str) -> Option<CrashKind> {
        Some(match name {
            "panic" => CrashKind::Panic,
            "native" => CrashKind::Native,
            "exception" => CrashKind::Exception,
            _ => return None,
        })
    }
}

/// What is written of a crash as it happens.
#[derive(Debug, Clone, Default)]
pub(crate) struct Draft {
    pub(crate) kind: Option<CrashKind>,
    pub(crate) message: String,
    pub(crate) location: Option<String>,
    pub(crate) thread: Option<String>,
    pub(crate) backtrace: Option<String>,
    pub(crate) breadcrumbs: Vec<String>,
    pub(crate) tags: Vec<(String, String)>,
    pub(crate) minidump: bool,
}

/// A new report's id: the time and the process, in hex.
pub(crate) fn new_id() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    format!("{:x}-{:x}", now.as_nanos(), std::process::id())
}

/// The version the app is, as `package.version` gives it.
pub(crate) fn app_version() -> &'static str {
    option_env!("VISO_APP_VERSION").unwrap_or("")
}

impl Draft {
    /// Writes it as `<id>.json` in `dir`.
    pub(crate) fn write(&self, dir: &Path, id: &str) -> std::io::Result<PathBuf> {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        let tags: Map<String, Value> = self
            .tags
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let report = json!({
            "format": FORMAT,
            "id": id,
            "kind": self.kind.unwrap_or(CrashKind::Native).name(),
            "time": time,
            "version": app_version(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "message": self.message,
            "location": self.location,
            "thread": self.thread,
            "backtrace": self.backtrace,
            "breadcrumbs": self.breadcrumbs,
            "tags": tags,
            "minidump": self.minidump.then(|| format!("{id}.dmp")),
        });
        fs::create_dir_all(dir)?;
        let path = dir.join(format!("{id}.json"));
        let staged = dir.join(format!(".{id}.json"));
        fs::write(&staged, report.to_string())?;
        fs::rename(&staged, &path)?;
        Ok(path)
    }
}

/// A crash of an earlier run, kept until it is sent or removed.
#[derive(Debug, Clone)]
pub struct Report {
    id: String,
    path: PathBuf,
    json: Value,
}

impl Report {
    /// The report at `path`, if it is one.
    pub(crate) fn read(path: &Path) -> Option<Report> {
        let text = fs::read_to_string(path).ok()?;
        let json: Value = serde_json::from_str(&text).ok()?;
        if json.get("format")?.as_str()? != FORMAT {
            return None;
        }
        Some(Report {
            id: json.get("id")?.as_str()?.to_owned(),
            path: path.to_owned(),
            json,
        })
    }

    fn text(&self, key: &str) -> Option<&str> {
        self.json.get(key).and_then(Value::as_str)
    }

    /// Its id, unique to it.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// What ended the run.
    pub fn kind(&self) -> CrashKind {
        self.text("kind")
            .and_then(CrashKind::parse)
            .unwrap_or(CrashKind::Native)
    }

    /// What it says happened: a panic's message, a signal's or an
    /// exception's name.
    pub fn message(&self) -> &str {
        self.text("message").unwrap_or_default()
    }

    /// Where a panic happened: `file:line:column`.
    pub fn location(&self) -> Option<&str> {
        self.text("location")
    }

    /// The version of the app that crashed.
    pub fn version(&self) -> &str {
        self.text("version").unwrap_or_default()
    }

    /// When it crashed.
    pub fn time(&self) -> SystemTime {
        let secs = self.json.get("time").and_then(Value::as_u64).unwrap_or(0);
        UNIX_EPOCH + Duration::from_secs(secs)
    }

    /// The backtrace a panic took, as the standard library writes it.
    pub fn backtrace(&self) -> Option<&str> {
        self.text("backtrace")
    }

    /// The lines kept before it crashed, oldest first.
    pub fn breadcrumbs(&self) -> Vec<&str> {
        self.json
            .get("breadcrumbs")
            .and_then(Value::as_array)
            .map(|lines| lines.iter().filter_map(Value::as_str).collect())
            .unwrap_or_default()
    }

    /// The value of the tag `key` the app set.
    pub fn tag(&self, key: &str) -> Option<&str> {
        self.json.get("tags")?.get(key)?.as_str()
    }

    /// Its minidump, the state of every thread as it crashed, when one
    /// was written.
    pub fn minidump(&self) -> Option<PathBuf> {
        let name = self.text("minidump")?;
        let path = self.path.with_file_name(name);
        path.exists().then_some(path)
    }

    /// The report as JSON, as it is sent.
    pub fn json(&self) -> String {
        self.json.to_string()
    }

    /// Deletes it and its minidump.
    pub fn remove(self) -> std::io::Result<()> {
        if let Some(dump) = self.minidump() {
            let _ = fs::remove_file(dump);
        }
        fs::remove_file(&self.path)
    }
}

/// The reports in `dir`, oldest first.
pub(crate) fn list(dir: &Path) -> Vec<Report> {
    let Ok(read) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut reports: Vec<Report> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension().is_some_and(|e| e == "json")
                && !p
                    .file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .filter_map(|p| Report::read(&p))
        .collect();
    reports.sort_by(|a, b| a.time().cmp(&b.time()).then_with(|| a.id.cmp(&b.id)));
    reports
}

/// Keeps the newest `keep` reports in `dir`, and no minidump without its
/// report.
pub(crate) fn prune(dir: &Path, keep: usize) {
    let reports = list(dir);
    let excess = reports.len().saturating_sub(keep);
    for report in reports.into_iter().take(excess) {
        let _ = report.remove();
    }
    let Ok(read) = fs::read_dir(dir) else {
        return;
    };
    for path in read.flatten().map(|e| e.path()) {
        let orphan = path.extension().is_some_and(|e| e == "dmp")
            && !path.with_extension("json").exists()
            // A dump being written has its report written after it.
            && fs::metadata(&path)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().unwrap_or_default() > Duration::from_secs(60));
        if orphan {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_reads_back_what_was_written() {
        let dir = std::env::temp_dir().join(format!("viso-crash-report-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let draft = Draft {
            kind: Some(CrashKind::Panic),
            message: "index out of bounds".into(),
            location: Some("src/main.rs:10:5".into()),
            thread: Some("main".into()),
            backtrace: Some("0: main".into()),
            breadcrumbs: vec!["opened".into(), "saved".into()],
            tags: vec![("user".into(), "7".into())],
            minidump: true,
        };
        draft.write(&dir, "a1").unwrap();
        fs::write(dir.join("a1.dmp"), b"MDMP").unwrap();
        let reports = list(&dir);
        assert_eq!(reports.len(), 1);
        let report = &reports[0];
        assert_eq!((report.id(), report.kind()), ("a1", CrashKind::Panic));
        assert_eq!(report.message(), "index out of bounds");
        assert_eq!(report.location(), Some("src/main.rs:10:5"));
        assert_eq!(report.breadcrumbs(), ["opened", "saved"]);
        assert_eq!(report.tag("user"), Some("7"));
        assert_eq!(report.minidump(), Some(dir.join("a1.dmp")));

        Draft::default().write(&dir, "b2").unwrap();
        Draft::default().write(&dir, "c3").unwrap();
        prune(&dir, 2);
        let ids: Vec<_> = list(&dir).iter().map(|r| r.id().to_owned()).collect();
        assert_eq!(ids, ["b2", "c3"]);
        assert!(!dir.join("a1.dmp").exists());
        fs::remove_dir_all(&dir).unwrap();
    }
}
