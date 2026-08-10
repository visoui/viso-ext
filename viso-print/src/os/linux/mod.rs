//! Linux: the XDG desktop portal's Print interface on the session bus.
//! `PreparePrint` shows the desktop's print dialog; `Print` then hands the
//! portal the document through an in-memory file, with the token that
//! names the user's settings. The exchange runs on a thread of its own.

use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::process::{Command, Stdio};

use viso_common::Completer;

use crate::{PrintJob, ServiceError, ServiceResult};

mod dbus;

pub(crate) fn is_supported() -> bool {
    dbus::has_print_portal()
}

pub(crate) fn print(job: PrintJob, done: Completer<()>) {
    let spawned = std::thread::Builder::new()
        .name("viso-print".into())
        .spawn(move || done.complete(run(&job)));
    // On failure the closure, and the answer in it, is dropped: cancelled.
    drop(spawned);
}

fn run(job: &PrintJob) -> ServiceResult<()> {
    if !dbus::has_print_portal() {
        return Err(ServiceError::Unsupported);
    }
    let file = document_file(job.pdf()).map_err(|e| ServiceError::Failed(e.to_string()))?;
    let parent = parent_window();
    match dbus::print(&parent, job.name(), file.as_raw_fd()) {
        Ok(dbus::Outcome::Done(_)) => Ok(()),
        Ok(dbus::Outcome::Cancelled) => Err(ServiceError::Cancelled),
        Ok(dbus::Outcome::Failed) => Err(ServiceError::Failed(
            "the print portal could not print the document".into(),
        )),
        Err(e) => Err(ServiceError::Failed(format!("print portal: {e}"))),
    }
}

/// An anonymous file holding `pdf`, read from its start: a memfd, else an
/// unlinked temporary file.
fn document_file(pdf: &[u8]) -> std::io::Result<File> {
    // SAFETY: a nul-terminated name; the fd, when valid, is owned below.
    let fd = unsafe { libc::memfd_create(c"viso-print.pdf".as_ptr(), libc::MFD_CLOEXEC) };
    let mut file = if fd >= 0 {
        // SAFETY: `fd` is a fresh descriptor this function owns.
        unsafe { File::from_raw_fd(fd) }
    } else {
        let path = std::env::temp_dir().join(format!(
            "viso-print-{}-{:?}.pdf",
            std::process::id(),
            std::thread::current().id()
        ));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        let _ = std::fs::remove_file(&path);
        file
    };
    file.write_all(pdf)?;
    file.seek(SeekFrom::Start(0))?;
    Ok(file)
}

/// The app's window as the portal names a parent, on X11 (or XWayland):
/// the active window, which is the app's while it asks to print. Empty
/// when there is none, which leaves the dialog unparented.
fn parent_window() -> String {
    if std::env::var_os("DISPLAY").is_none() {
        return String::new();
    }
    active_x11_window()
        .map(|xid| format!("x11:{xid:x}"))
        .unwrap_or_default()
}

/// The X11 `_NET_ACTIVE_WINDOW`, read through `xprop`.
fn active_x11_window() -> Option<u64> {
    let output = Command::new("xprop")
        .args(["-root", "-notype", "_NET_ACTIVE_WINDOW"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    // "_NET_ACTIVE_WINDOW: window id # 0x2600011"
    let text = String::from_utf8_lossy(&output.stdout);
    let hex = text.rsplit("0x").next()?.trim();
    u64::from_str_radix(hex, 16).ok().filter(|&id| id != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_document_file_reads_back_from_its_start() {
        let pdf = crate::tests::sample_pdf();
        let mut file = document_file(&pdf).unwrap();
        let mut back = Vec::new();
        file.read_to_end(&mut back).unwrap();
        assert_eq!(back, pdf);
    }
}
