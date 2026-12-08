//! macOS: the disk image attached where no one sees it, its `.app` copied
//! beside the installed one with `ditto` (which keeps the signature, the
//! extended attributes and the links), and the two swapped, the old bundle
//! put back if the swap fails.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::UpdateError;

/// Runs `tool` with `args`, its error output the failure.
fn run(tool: &str, args: &[&std::ffi::OsStr]) -> Result<(), UpdateError> {
    let out = Command::new(tool)
        .args(args)
        .output()
        .map_err(|e| UpdateError::Install(format!("{tool}: {e}")))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(UpdateError::Install(format!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}

/// A new directory to attach the image at.
fn mount_point() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    std::env::temp_dir().join(format!(
        "viso-update-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

pub(super) fn install(dmg: &Path, app: &Path) -> Result<(), UpdateError> {
    let mount = mount_point();
    fs::create_dir_all(&mount).map_err(|e| UpdateError::Install(e.to_string()))?;
    let attached = run(
        "/usr/bin/hdiutil",
        &[
            "attach".as_ref(),
            "-nobrowse".as_ref(),
            "-readonly".as_ref(),
            "-noautoopen".as_ref(),
            "-mountpoint".as_ref(),
            mount.as_os_str(),
            dmg.as_os_str(),
        ],
    );
    let result = attached.and_then(|()| replace(&mount, app));
    let _ = run(
        "/usr/bin/hdiutil",
        &["detach".as_ref(), mount.as_os_str(), "-force".as_ref()],
    );
    let _ = fs::remove_dir(&mount);
    result
}

/// Puts the `.app` the image at `mount` holds in the place of `app`.
fn replace(mount: &Path, app: &Path) -> Result<(), UpdateError> {
    let source = fs::read_dir(mount)
        .map_err(|e| UpdateError::Install(e.to_string()))?
        .flatten()
        .map(|entry| entry.path())
        .find(|path| path.extension().is_some_and(|e| e == "app") && path.is_dir())
        .ok_or_else(|| UpdateError::Install("the disk image holds no app".into()))?;
    let parent = app
        .parent()
        .ok_or_else(|| UpdateError::NotInstalled("the app has no folder".into()))?;
    let name = app.file_name().unwrap_or_default().to_string_lossy();
    let new = parent.join(format!(".{name}.viso-new"));
    let old = parent.join(format!(".{name}.viso-old"));
    let _ = fs::remove_dir_all(&new);
    let _ = fs::remove_dir_all(&old);
    if let Err(e) = fs::create_dir(&new) {
        return Err(if e.kind() == std::io::ErrorKind::PermissionDenied {
            UpdateError::NotWritable(parent.to_owned())
        } else {
            UpdateError::Install(format!("{}: {e}", new.display()))
        });
    }
    if let Err(e) = run("/usr/bin/ditto", &[source.as_os_str(), new.as_os_str()]) {
        let _ = fs::remove_dir_all(&new);
        return Err(e);
    }
    if let Err(e) = fs::rename(app, &old) {
        let _ = fs::remove_dir_all(&new);
        return Err(UpdateError::Install(format!("{}: {e}", app.display())));
    }
    if let Err(e) = fs::rename(&new, app) {
        let _ = fs::rename(&old, app);
        let _ = fs::remove_dir_all(&new);
        return Err(UpdateError::Install(format!("{}: {e}", app.display())));
    }
    let _ = fs::remove_dir_all(&old);
    Ok(())
}
