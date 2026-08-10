//! A pseudo-terminal and the child process on it.
//!
//! [`spawn`] opens a pseudo-terminal of a size in cells, starts a program on
//! its far side as a session leader with it as its controlling terminal, and
//! hands back the [`Pty`] (write the user's input, resize, kill, wait) and an
//! [`Output`] that reads what the program writes — on a background thread,
//! since a read blocks until the program writes or exits.
//!
//! * **Unix** (macOS, Linux, the BSDs, Android): `openpty`, a child that calls
//!   `setsid` and takes the terminal with `TIOCSCTTY`, `TIOCSWINSZ` to resize.
//! * **Windows**: a ConPTY (`CreatePseudoConsole`) on two pipes, the child
//!   started with it in its attribute list; `ResizePseudoConsole` to resize.
//!
//! The output ends (a read returns 0) once the program and every process it
//! left holding the terminal have exited.

use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

mod os;

/// What to run on the terminal.
#[derive(Debug, Clone)]
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub struct Command {
    program: OsString,
    args: Vec<OsString>,
    env: Vec<(OsString, OsString)>,
    cwd: Option<PathBuf>,
}

impl Command {
    /// Run `program`, found on the `PATH` when it has no directory.
    pub fn new(program: impl Into<OsString>) -> Self {
        Command {
            program: program.into(),
            args: Vec::new(),
            env: vec![("TERM".into(), "xterm-256color".into())],
            cwd: None,
        }
    }

    /// The user's login shell: `$SHELL` (or `/bin/sh`) on Unix, `%COMSPEC%`
    /// (or `cmd.exe`) on Windows.
    pub fn shell() -> Self {
        #[cfg(windows)]
        let program = std::env::var_os("COMSPEC").unwrap_or_else(|| "cmd.exe".into());
        #[cfg(not(windows))]
        let program = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
        Command::new(program)
    }

    /// Add an argument.
    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Add arguments.
    pub fn args<S: Into<OsString>>(mut self, args: impl IntoIterator<Item = S>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Set an environment variable for the program (it inherits the rest;
    /// `TERM` is `xterm-256color` unless set here).
    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        let key = key.into();
        self.env.retain(|(k, _)| *k != key);
        self.env.push((key, value.into()));
        self
    }

    /// Start it in `dir`.
    pub fn cwd(mut self, dir: impl Into<PathBuf>) -> Self {
        self.cwd = Some(dir.into());
        self
    }
}

/// A terminal's size in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

/// The near side of a pseudo-terminal with a program running on it.
pub struct Pty {
    inner: os::Pty,
}

/// What the program writes to its terminal, read as a stream.
pub struct Output {
    inner: os::Output,
}

/// Opens a pseudo-terminal of `cols` × `rows` cells and starts `command` on
/// it.
pub fn spawn(command: &Command, cols: u16, rows: u16) -> io::Result<(Pty, Output)> {
    let size = Size {
        cols: cols.max(1),
        rows: rows.max(1),
    };
    let (pty, output) = os::spawn(command, size)?;
    Ok((Pty { inner: pty }, Output { inner: output }))
}

impl Pty {
    /// Writes `bytes` as typed input: keys, pasted text, escape sequences.
    pub fn write(&self, bytes: &[u8]) -> io::Result<()> {
        self.inner.write(bytes)
    }

    /// Tells the program the terminal is now `cols` × `rows` cells.
    pub fn resize(&self, cols: u16, rows: u16) -> io::Result<()> {
        self.inner.resize(Size {
            cols: cols.max(1),
            rows: rows.max(1),
        })
    }

    /// The program's process id.
    pub fn pid(&self) -> u32 {
        self.inner.pid()
    }

    /// Its exit code once it has exited, without waiting.
    pub fn try_wait(&self) -> io::Result<Option<i32>> {
        self.inner.try_wait()
    }

    /// Waits for it to exit and gives its exit code.
    pub fn wait(&self) -> io::Result<i32> {
        self.inner.wait()
    }

    /// Ends it (`SIGHUP` then the terminal closed on Unix, `TerminateProcess`
    /// on Windows).
    pub fn kill(&self) -> io::Result<()> {
        self.inner.kill()
    }
}

impl io::Read for Output {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Output {
    /// Reads on a thread of its own, calling `each` with every chunk the
    /// program writes and `done` once the stream ends.
    pub fn forward(
        mut self,
        mut each: impl FnMut(&[u8]) + Send + 'static,
        done: impl FnOnce() + Send + 'static,
    ) -> std::thread::JoinHandle<()> {
        std::thread::Builder::new()
            .name("viso-pty".into())
            .spawn(move || {
                let mut buf = vec![0u8; 16 * 1024];
                loop {
                    match io::Read::read(&mut self, &mut buf) {
                        Ok(0) => break,
                        Ok(n) => each(&buf[..n]),
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
                done();
            })
            .expect("spawn the pty reader")
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn a_program_writes_to_the_terminal_and_exits() {
        // The terminal's own size: `tput` would read a COLUMNS the test
        // inherits first.
        let cmd = Command::new("/bin/sh")
            .args(["-c", "printf 'cols=%s' \"$(stty size | cut -d' ' -f2)\""]);
        let (pty, mut out) = spawn(&cmd, 93, 21).expect("spawn");
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        assert_eq!(pty.wait().expect("wait"), 0);
        let text = String::from_utf8_lossy(&seen);
        assert!(text.contains("cols=93"), "{text}");
    }

    #[test]
    fn input_reaches_the_program_and_a_resize_is_seen() {
        let cmd = Command::new("/bin/sh").args(["-c", "read line; stty size; echo got:$line"]);
        let (pty, mut out) = spawn(&cmd, 80, 24).expect("spawn");
        pty.resize(100, 30).expect("resize");
        pty.write(b"hello\n").expect("write");
        let mut seen = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match out.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
        let text = String::from_utf8_lossy(&seen);
        assert!(text.contains("got:hello"), "{text}");
        assert!(text.contains("30 100"), "{text}");
        assert_eq!(pty.wait().expect("wait"), 0);
    }
}
