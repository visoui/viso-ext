//! Chrome for the tests that call a page: headless, its candidates as
//! addresses, its sound starting by itself, a fake camera and microphone
//! there without asking.

use std::path::PathBuf;
use std::process::{Child, Command, Stdio};

/// Chrome, headless, on a profile of its own that goes with it.
pub struct Chrome {
    child: Child,
    profile: PathBuf,
}

impl Chrome {
    /// Where Chrome is: `CHROME`, else where it is installed.
    pub fn find() -> Option<PathBuf> {
        if let Some(path) = std::env::var_os("CHROME") {
            return Some(path.into());
        }
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/usr/bin/google-chrome",
            "/usr/bin/chromium",
            "/usr/bin/chromium-browser",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        ]
        .into_iter()
        .map(PathBuf::from)
        .find(|path| path.exists())
    }

    /// Chrome, headless, at `url`.
    pub fn open(binary: &PathBuf, url: &str) -> Chrome {
        static RUN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let run = RUN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let profile =
            std::env::temp_dir().join(format!("viso-rtc-chrome-{}-{run}", std::process::id()));
        let child = Command::new(binary)
            .args([
                "--headless=new",
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-gpu",
                "--disable-extensions",
                // The page's candidates as addresses, not `.local` names.
                "--disable-features=WebRtcHideLocalIpsWithMdns",
                // Its sound starting by itself, and silent.
                "--autoplay-policy=no-user-gesture-required",
                "--mute-audio",
                // A camera of its own, there without asking.
                "--use-fake-device-for-media-stream",
                "--use-fake-ui-for-media-stream",
            ])
            .arg(format!("--user-data-dir={}", profile.display()))
            .arg(url)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("Chrome starts");
        Chrome { child, profile }
    }
}

impl Drop for Chrome {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.profile);
    }
}
