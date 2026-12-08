//! A panic and a native crash, each in a child process this test starts,
//! leave their reports and minidumps, and a report is sent as a form.
//! The test's own `main` is the child, and the monitor the child starts.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use viso_crash::{Config, CrashKind, Crashes, Report};

const MODE: &str = "VISO_CRASH_TEST_MODE";
const DIR: &str = "VISO_CRASH_TEST_DIR";
const NATIVE: bool = cfg!(any(target_os = "macos", windows, target_os = "linux"));

fn main() {
    if let (Some(mode), Some(dir)) = (std::env::var(MODE).ok(), std::env::var_os(DIR)) {
        child(&mode, PathBuf::from(dir));
        return;
    }
    let tests: [(&str, fn()); 5] = [
        ("a_clean_run_leaves_nothing", a_clean_run_leaves_nothing),
        (
            "a_panic_leaves_its_report_and_minidump",
            a_panic_leaves_its_report_and_minidump,
        ),
        (
            "a_native_crash_leaves_a_minidump",
            a_native_crash_leaves_a_minidump,
        ),
        (
            "a_panic_that_aborts_leaves_one_report",
            a_panic_that_aborts_leaves_one_report,
        ),
        ("a_report_is_sent_as_a_form", a_report_is_sent_as_a_form),
    ];
    let filter: Vec<String> = std::env::args()
        .skip(1)
        .filter(|a| !a.starts_with('-'))
        .collect();
    let mut failed = 0;
    for (name, test) in tests {
        if !filter.is_empty() && !filter.iter().any(|f| name.contains(f.as_str())) {
            continue;
        }
        match std::panic::catch_unwind(test) {
            Ok(()) => println!("test {name} ... ok"),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed += 1;
            }
        }
    }
    if failed > 0 {
        std::process::exit(1);
    }
}

/// The child: it installs the reporter, logs, tags and crashes as `mode`
/// says.
fn child(mode: &str, dir: PathBuf) {
    viso_crash::install(Config::new().dir(&dir));
    viso_crash::breadcrumb("opened the note");
    viso_crash::set_tag("channel", "beta");
    match mode {
        "panic" => panic!("the note is gone"),
        // A panic where it cannot unwind, as in a system's callback: the
        // process aborts once the hook ran.
        "abort" => lost(),
        "native" => {
            // SAFETY: none: this writes where nothing is mapped, to crash.
            unsafe { std::ptr::without_provenance_mut::<u8>(16).write_volatile(1) }
        }
        _ => {}
    }
}

extern "C" fn lost() {
    panic!("the note is lost");
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-crash-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Runs the child as `mode`, then the report it left, once there is one.
/// A child the system has not ended by then is ended: where a crash
/// reporter of the machine's holds a crashed process, it would wait.
fn crash(mode: &str, dir: &Path) -> Report {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .env(MODE, mode)
        .env(DIR, dir)
        .spawn()
        .unwrap();
    let started = Instant::now();
    let report = loop {
        if let Some(report) = Crashes::at(dir).reports().pop() {
            break report;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no report in {}",
            dir.display()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    let ended = Instant::now();
    loop {
        match child.try_wait().unwrap() {
            Some(status) => {
                assert!(!status.success(), "the child crashed");
                break;
            }
            None if ended.elapsed() > Duration::from_secs(2) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            None => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    report
}

fn is_minidump(report: &Report) -> bool {
    report
        .minidump()
        .and_then(|path| std::fs::read(path).ok())
        .is_some_and(|bytes| bytes.starts_with(b"MDMP"))
}

fn a_clean_run_leaves_nothing() {
    let dir = scratch("clean");
    let status = Command::new(std::env::current_exe().unwrap())
        .env(MODE, "clean")
        .env(DIR, &dir)
        .status()
        .unwrap();
    assert!(status.success());
    assert!(Crashes::at(&dir).reports().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn a_panic_leaves_its_report_and_minidump() {
    let dir = scratch("panic");
    let report = crash("panic", &dir);
    assert_eq!(report.kind(), CrashKind::Panic);
    assert_eq!(report.message(), "the note is gone");
    assert!(
        report.location().is_some_and(|l| l.contains("crash.rs")),
        "{:?}",
        report.location()
    );
    assert!(report.backtrace().is_some_and(|b| !b.is_empty()));
    assert_eq!(report.breadcrumbs(), ["opened the note"]);
    assert_eq!(report.tag("channel"), Some("beta"));
    assert_eq!(is_minidump(&report), NATIVE, "{:?}", report.minidump());
    report.remove().unwrap();
    assert!(Crashes::at(&dir).reports().is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

fn a_native_crash_leaves_a_minidump() {
    if !NATIVE {
        return;
    }
    let dir = scratch("native");
    let report = crash("native", &dir);
    assert_eq!(report.kind(), CrashKind::Native);
    let expected = if cfg!(target_os = "macos") {
        "EXC_BAD_ACCESS"
    } else if cfg!(windows) {
        "EXCEPTION_ACCESS_VIOLATION"
    } else {
        "SIGSEGV"
    };
    assert_eq!(report.message(), expected);
    assert_eq!(report.breadcrumbs(), ["opened the note"]);
    assert_eq!(report.tag("channel"), Some("beta"));
    assert!(is_minidump(&report), "{:?}", report.minidump());
    let _ = std::fs::remove_dir_all(&dir);
}

fn a_panic_that_aborts_leaves_one_report() {
    let dir = scratch("abort");
    let report = crash("abort", &dir);
    assert_eq!(
        (report.kind(), report.message()),
        (CrashKind::Panic, "the note is lost")
    );
    // The abort after it is the end it tells of.
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(Crashes::at(&dir).reports().len(), 1);
    let _ = std::fs::remove_dir_all(&dir);
}

fn a_report_is_sent_as_a_form() {
    // The web has no thread to wait for a request on.
    #[cfg(not(target_arch = "wasm32"))]
    sent_as_a_form();
}

#[cfg(not(target_arch = "wasm32"))]
fn sent_as_a_form() {
    use viso_net::{Client, Method, Mock, Reply, block_on};

    let dir = scratch("send");
    let report = crash("panic", &dir);
    let mock = Mock::new().on(Method::Post, "/notes", |_| Reply::new(200));
    let client = Client::builder().transport(mock.clone()).build();
    block_on(report.send_with(&client, "https://crash.example.com/notes")).unwrap();
    let sent = &mock.requests()[0];
    assert_eq!(sent.url, "https://crash.example.com/notes");
    let kind = sent.headers.get("content-type").unwrap_or_default();
    assert!(kind.starts_with("multipart/form-data"), "{kind}");
    let _ = std::fs::remove_dir_all(&dir);
}
