//! `openpty`, and a child that leads a session on the far side.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::process::{Child, Stdio};
use std::sync::Mutex;

use crate::{Command, Size};

pub(crate) struct Pty {
    master: File,
    child: Mutex<Child>,
    pid: u32,
}

pub(crate) struct Output {
    master: File,
}

fn winsize(size: Size) -> libc::winsize {
    libc::winsize {
        ws_row: size.rows,
        ws_col: size.cols,
        ws_xpixel: 0,
        ws_ypixel: 0,
    }
}

pub(crate) fn spawn(command: &Command, size: Size) -> io::Result<(Pty, Output)> {
    let mut master: libc::c_int = -1;
    let mut slave: libc::c_int = -1;
    let mut ws = winsize(size);
    // SAFETY: both out-pointers are valid for writes; the name buffer is null
    // (not asked for), the termios null (the system's defaults) and the window
    // size points at a live `winsize`.
    // The window size is `*mut` on the BSDs and macOS, `*const` elsewhere.
    #[allow(clippy::unnecessary_mut_passed)]
    let r = unsafe {
        libc::openpty(
            &mut master,
            &mut slave,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        )
    };
    if r != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `openpty` returned two fresh descriptors this function now owns.
    let (master, slave) = unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    set_cloexec(master.as_raw_fd())?;

    let mut cmd = std::process::Command::new(&command.program);
    cmd.args(&command.args);
    for (k, v) in &command.env {
        cmd.env(k, v);
    }
    if let Some(dir) = &command.cwd {
        cmd.current_dir(dir);
    }
    cmd.stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave.try_clone()?));
    let slave_fd = slave.as_raw_fd();
    // SAFETY: the hook runs in the child between fork and exec and calls only
    // async-signal-safe functions (`setsid`, `ioctl`), touching no memory the
    // parent's other threads could hold locked.
    unsafe {
        cmd.pre_exec(move || {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            #[allow(clippy::useless_conversion)]
            if libc::ioctl(slave_fd, libc::TIOCSCTTY.into(), 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = cmd.spawn()?;
    // The child holds its own copies; the parent's would keep the terminal
    // open past the child's exit and the output would never end.
    drop(slave);
    let pid = child.id();
    let reader = File::from(master.try_clone()?);
    Ok((
        Pty {
            master: File::from(master),
            child: Mutex::new(child),
            pid,
        },
        Output { master: reader },
    ))
}

fn set_cloexec(fd: libc::c_int) -> io::Result<()> {
    // SAFETY: `fd` is a live descriptor this module owns.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    // SAFETY: as above; FD_CLOEXEC is a valid descriptor flag.
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

impl Pty {
    pub(crate) fn write(&self, bytes: &[u8]) -> io::Result<()> {
        (&self.master).write_all(bytes)
    }

    pub(crate) fn resize(&self, size: Size) -> io::Result<()> {
        let ws = winsize(size);
        // SAFETY: the master descriptor is live and `ws` a valid winsize.
        #[allow(clippy::useless_conversion)]
        let r = unsafe { libc::ioctl(self.master.as_raw_fd(), libc::TIOCSWINSZ.into(), &ws) };
        if r == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<i32>> {
        let mut child = self.child.lock().expect("child lock");
        Ok(child.try_wait()?.map(code))
    }

    pub(crate) fn wait(&self) -> io::Result<i32> {
        let mut child = self.child.lock().expect("child lock");
        Ok(code(child.wait()?))
    }

    pub(crate) fn kill(&self) -> io::Result<()> {
        // SAFETY: signalling the session we started; a gone pid fails harmlessly.
        unsafe {
            libc::kill(-(self.pid as libc::pid_t), libc::SIGHUP);
        }
        let mut child = self.child.lock().expect("child lock");
        match child.kill() {
            Err(e) if e.kind() != io::ErrorKind::InvalidInput => Err(e),
            _ => Ok(()),
        }
    }
}

impl Output {
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.master.read(buf) {
            // Linux reports the far side's last close as EIO: the stream's end.
            Err(e) if e.raw_os_error() == Some(libc::EIO) => Ok(0),
            r => r,
        }
    }
}
