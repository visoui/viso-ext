//! A ConPTY on two pipes, the child started with it.

use std::ffi::OsStr;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Storage::FileSystem::{ReadFile, WriteFile};
use windows::Win32::System::Console::{
    COORD, ClosePseudoConsole, CreatePseudoConsole, HPCON, ResizePseudoConsole,
};
use windows::Win32::System::Pipes::CreatePipe;
use windows::Win32::System::Threading::{
    CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
    EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
    LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE, PROCESS_INFORMATION,
    STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject,
};
use windows::core::{PCWSTR, PWSTR};

use crate::{Command, Size};

/// The `io::Error` of a failed call: its Win32 code where the HRESULT
/// carries one.
fn win(e: windows::core::Error) -> io::Error {
    let hr = e.code().0 as u32;
    if hr & 0xFFFF_0000 == 0x8007_0000 {
        io::Error::from_raw_os_error((hr & 0xFFFF) as i32)
    } else {
        io::Error::other(format!("HRESULT {hr:#010x}"))
    }
}

/// A handle closed when dropped.
struct Owned(HANDLE);

// SAFETY: a kernel handle may be used from any thread.
unsafe impl Send for Owned {}
// SAFETY: as above; the calls made on it are thread-safe kernel calls.
unsafe impl Sync for Owned {}

impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: the handle is owned here and closed once.
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

pub(crate) struct Pty {
    console: Mutex<Option<HPCON>>,
    input: Owned,
    process: Owned,
    _thread: Owned,
    pid: u32,
}

// SAFETY: the pseudo-console handle is only used under its mutex.
unsafe impl Send for Pty {}
// SAFETY: as above.
unsafe impl Sync for Pty {}

pub(crate) struct Output {
    pipe: Owned,
}

fn coord(size: Size) -> COORD {
    COORD {
        X: size.cols.min(i16::MAX as u16) as i16,
        Y: size.rows.min(i16::MAX as u16) as i16,
    }
}

/// The command line: each argument quoted the way `CommandLineToArgvW` reads.
fn command_line(command: &Command) -> Vec<u16> {
    let mut line = String::new();
    for (i, arg) in std::iter::once(&command.program)
        .chain(&command.args)
        .enumerate()
    {
        if i > 0 {
            line.push(' ');
        }
        let arg = arg.to_string_lossy();
        if !arg.is_empty() && !arg.contains([' ', '\t', '"']) {
            line.push_str(&arg);
            continue;
        }
        line.push('"');
        let mut slashes = 0;
        for c in arg.chars() {
            match c {
                '\\' => slashes += 1,
                '"' => {
                    line.extend(std::iter::repeat_n('\\', slashes * 2 + 1));
                    line.push('"');
                    slashes = 0;
                }
                _ => {
                    line.extend(std::iter::repeat_n('\\', slashes));
                    line.push(c);
                    slashes = 0;
                }
            }
        }
        line.extend(std::iter::repeat_n('\\', slashes * 2));
        line.push('"');
    }
    OsStr::new(&line).encode_wide().chain([0]).collect()
}

/// The environment block: the parent's, with the command's set over it.
fn environment(command: &Command) -> Vec<u16> {
    let mut vars: Vec<(std::ffi::OsString, std::ffi::OsString)> = std::env::vars_os()
        .filter(|(k, _)| !command.env.iter().any(|(c, _)| c.eq_ignore_ascii_case(k)))
        .collect();
    vars.extend(command.env.iter().cloned());
    vars.sort_by_key(|a| a.0.to_ascii_uppercase());
    let mut block = Vec::new();
    for (k, v) in vars {
        block.extend(k.encode_wide());
        block.push(u16::from(b'='));
        block.extend(v.encode_wide());
        block.push(0);
    }
    block.push(0);
    block
}

pub(crate) fn spawn(command: &Command, size: Size) -> io::Result<(Pty, Output)> {
    // SAFETY: every out-pointer below points at a live local; each handle
    // made is owned by an `Owned` (or the console by the `Pty`) from here on.
    unsafe {
        let (mut in_read, mut in_write) = (HANDLE::default(), HANDLE::default());
        let (mut out_read, mut out_write) = (HANDLE::default(), HANDLE::default());
        CreatePipe(&mut in_read, &mut in_write, None, 0).map_err(win)?;
        let (in_read, in_write) = (Owned(in_read), Owned(in_write));
        CreatePipe(&mut out_read, &mut out_write, None, 0).map_err(win)?;
        let (out_read, out_write) = (Owned(out_read), Owned(out_write));
        let console = CreatePseudoConsole(coord(size), in_read.0, out_write.0, 0).map_err(win)?;
        // The console holds its own; ours would keep the output open.
        drop(in_read);
        drop(out_write);

        let mut bytes = 0usize;
        let _ = InitializeProcThreadAttributeList(None, 1, None, &mut bytes);
        let mut list = vec![0u8; bytes];
        let attrs = LPPROC_THREAD_ATTRIBUTE_LIST(list.as_mut_ptr().cast());
        InitializeProcThreadAttributeList(Some(attrs), 1, None, &mut bytes).map_err(win)?;
        UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
            Some(console.0 as *const std::ffi::c_void),
            std::mem::size_of::<HPCON>(),
            None,
            None,
        )
        .map_err(win)?;

        let mut info = STARTUPINFOEXW::default();
        info.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
        info.lpAttributeList = attrs;
        let mut line = command_line(command);
        let env = environment(command);
        let cwd: Option<Vec<u16>> = command
            .cwd
            .as_ref()
            .map(|d| d.as_os_str().encode_wide().chain([0]).collect());
        let mut process = PROCESS_INFORMATION::default();
        let made = CreateProcessW(
            PCWSTR::null(),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
            Some(env.as_ptr().cast()),
            cwd.as_ref().map_or(PCWSTR::null(), |c| PCWSTR(c.as_ptr())),
            &info.StartupInfo,
            &mut process,
        );
        DeleteProcThreadAttributeList(attrs);
        if let Err(e) = made {
            ClosePseudoConsole(console);
            return Err(win(e));
        }
        Ok((
            Pty {
                console: Mutex::new(Some(console)),
                input: in_write,
                process: Owned(process.hProcess),
                _thread: Owned(process.hThread),
                pid: process.dwProcessId,
            },
            Output { pipe: out_read },
        ))
    }
}

impl Pty {
    pub(crate) fn write(&self, mut bytes: &[u8]) -> io::Result<()> {
        while !bytes.is_empty() {
            let mut wrote = 0u32;
            // SAFETY: the pipe handle is live; `bytes` outlives the call.
            unsafe { WriteFile(self.input.0, Some(bytes), Some(&mut wrote), None) }.map_err(win)?;
            bytes = &bytes[wrote as usize..];
        }
        Ok(())
    }

    pub(crate) fn resize(&self, size: Size) -> io::Result<()> {
        let console = self.console.lock().expect("console lock");
        match *console {
            // SAFETY: the console is live while it is in the mutex.
            Some(c) => unsafe { ResizePseudoConsole(c, coord(size)) }.map_err(win),
            None => Ok(()),
        }
    }

    pub(crate) fn pid(&self) -> u32 {
        self.pid
    }

    fn exit_code(&self) -> io::Result<i32> {
        let mut code = 0u32;
        // SAFETY: the process handle is live.
        unsafe { GetExitCodeProcess(self.process.0, &mut code) }.map_err(win)?;
        Ok(code as i32)
    }

    /// Closes the console once the program is gone, which ends the output.
    fn close(&self) {
        if let Some(c) = self.console.lock().expect("console lock").take() {
            // SAFETY: taken out of the mutex, so closed once.
            unsafe { ClosePseudoConsole(c) };
        }
    }

    pub(crate) fn try_wait(&self) -> io::Result<Option<i32>> {
        // SAFETY: the process handle is live.
        match unsafe { WaitForSingleObject(self.process.0, 0) } {
            WAIT_OBJECT_0 => {
                self.close();
                self.exit_code().map(Some)
            }
            WAIT_TIMEOUT => Ok(None),
            _ => Err(io::Error::last_os_error()),
        }
    }

    pub(crate) fn wait(&self) -> io::Result<i32> {
        // SAFETY: the process handle is live.
        if unsafe { WaitForSingleObject(self.process.0, INFINITE) } != WAIT_OBJECT_0 {
            return Err(io::Error::last_os_error());
        }
        self.close();
        self.exit_code()
    }

    pub(crate) fn kill(&self) -> io::Result<()> {
        // SAFETY: the process handle is live.
        unsafe { TerminateProcess(self.process.0, 1) }.map_err(win)?;
        self.close();
        Ok(())
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        self.close();
    }
}

impl Output {
    pub(crate) fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let mut got = 0u32;
        // SAFETY: the pipe handle is live; `buf` outlives the call.
        match unsafe { ReadFile(self.pipe.0, Some(buf), Some(&mut got), None) } {
            Ok(()) => Ok(got as usize),
            // A broken pipe is the console closing: the stream's end.
            Err(e) if e.code().0 as u32 == 0x8007_006D => Ok(0),
            Err(e) => Err(win(e)),
        }
    }
}
