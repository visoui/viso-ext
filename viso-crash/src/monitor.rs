//! Native crashes on macOS, Windows and Linux: the app's own program,
//! started again as a monitor, writes the crashed process's minidump.
//!
//! A crash handler in the app (Mach exception ports on macOS, an unhandled
//! exception filter on Windows, signal handlers on Linux) asks the monitor
//! over a local socket for the dump, and waits while it is written: a
//! process whose heap or stack is broken cannot be trusted to write its
//! own. The monitor keeps the lines and tags the app sends it, writes the
//! report beside the dump, and ends when the app does.

use std::collections::VecDeque;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use minidumper::{Client, LoopAction, MinidumpBinary, Server, ServerHandler, SocketName};

use crate::report::{CrashKind, Draft, new_id};

/// The variables a monitor is started with: its socket, and the folder
/// reports go in.
const MONITOR_ENV: &str = "VISO_CRASH_MONITOR";
const DIR_ENV: &str = "VISO_CRASH_DIR";

/// What the app tells the monitor.
pub(crate) const BREADCRUMB: u32 = 1;
const PANIC: u32 = 2;
pub(crate) const TAG: u32 = 3;
const REASON: u32 = 4;

/// The crash handler, and the monitor's socket.
struct Watch {
    handler: crash_handler::CrashHandler,
    socket: PathBuf,
}

static WATCH: OnceLock<Mutex<Watch>> = OnceLock::new();

/// The app's line to its monitor, read by the crash handler without a
/// lock. A line it replaces is never freed, so a handler still using it
/// is never left with a dangling one.
static CLIENT: AtomicPtr<Client> = AtomicPtr::new(std::ptr::null_mut());

/// Whoever sends the monitor a message, one at a time: the crash handler
/// alone sends without it, as nothing else runs then.
static SENDING: Mutex<()> = Mutex::new(());

fn client() -> Option<&'static Client> {
    let client = CLIENT.load(Ordering::Acquire);
    // SAFETY: a pointer stored is a leaked box's, valid for the process.
    (!client.is_null()).then(|| unsafe { &*client })
}

fn set_client(client: Client) {
    CLIENT.store(Box::into_raw(Box::new(client)), Ordering::Release);
}

/// Runs this process as the monitor, if it was started as one: it never
/// returns then.
pub(crate) fn serve_if_monitor() {
    let Some(socket) = std::env::var_os(MONITOR_ENV) else {
        return;
    };
    let dir = std::env::var_os(DIR_ENV).map(PathBuf::from);
    if let Some(dir) = dir {
        serve(Path::new(&socket), dir);
    }
    std::process::exit(0);
}

fn serve(socket: &Path, dir: PathBuf) {
    let Ok(mut server) = Server::with_name(SocketName::Path(socket)) else {
        return;
    };
    let handler = Handler {
        dir,
        state: Mutex::default(),
    };
    let shutdown = std::sync::atomic::AtomicBool::new(false);
    let _ = server.run(Box::new(handler), &shutdown, None);
    let _ = std::fs::remove_file(socket);
}

#[derive(Default)]
struct Heard {
    breadcrumbs: VecDeque<String>,
    tags: Vec<(String, String)>,
    /// The panic the next dump is of, by its report's id.
    panic: Option<String>,
    /// What the last crash was, as the app's handler saw it.
    reason: Option<Vec<u8>>,
    /// The dump being written: its id, and whether a panic's report is
    /// the app's to write.
    writing: Option<(String, bool)>,
}

struct Handler {
    dir: PathBuf,
    state: Mutex<Heard>,
}

impl Handler {
    fn heard(&self) -> std::sync::MutexGuard<'_, Heard> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl ServerHandler for Handler {
    fn create_minidump_file(&self) -> Result<(File, PathBuf), std::io::Error> {
        let mut heard = self.heard();
        let (id, panic) = match heard.panic.take() {
            Some(id) => (id, true),
            None => (new_id(), false),
        };
        std::fs::create_dir_all(&self.dir)?;
        let path = self.dir.join(format!("{id}.dmp"));
        let file = File::create(&path)?;
        heard.writing = Some((id, panic));
        Ok((file, path))
    }

    fn on_minidump_created(&self, result: Result<MinidumpBinary, minidumper::Error>) -> LoopAction {
        let mut heard = self.heard();
        let Some((id, panic)) = heard.writing.take() else {
            return LoopAction::Continue;
        };
        let written = match result {
            Ok(mut dump) => {
                use std::io::Write;
                dump.file.flush().is_ok()
            }
            Err(_) => {
                let _ = std::fs::remove_file(self.dir.join(format!("{id}.dmp")));
                false
            }
        };
        // A panic's report is the app's to write: it knows the message.
        if panic {
            return LoopAction::Continue;
        }
        {
            let draft = Draft {
                kind: Some(CrashKind::Native),
                message: heard
                    .reason
                    .take()
                    .map_or_else(|| "crashed".to_owned(), |r| reason(&r)),
                breadcrumbs: heard.breadcrumbs.iter().cloned().collect(),
                tags: heard.tags.clone(),
                minidump: written,
                ..Draft::default()
            };
            let _ = draft.write(&self.dir, &id);
        }
        // The app is ending.
        LoopAction::Exit
    }

    fn on_message(&self, kind: u32, buffer: Vec<u8>) {
        let mut heard = self.heard();
        let text = || String::from_utf8_lossy(&buffer).into_owned();
        match kind {
            BREADCRUMB => {
                if heard.breadcrumbs.len() == crate::KEPT_LINES {
                    heard.breadcrumbs.pop_front();
                }
                heard.breadcrumbs.push_back(text());
            }
            PANIC => heard.panic = Some(text()),
            TAG => {
                let tag = text();
                if let Some((key, value)) = tag.split_once('\0') {
                    heard.tags.retain(|(k, _)| k != key);
                    heard.tags.push((key.to_owned(), value.to_owned()));
                }
            }
            REASON => heard.reason = Some(buffer),
            _ => {}
        }
    }

    fn on_client_disconnected(&self, clients: usize) -> LoopAction {
        if clients == 0 {
            LoopAction::Exit
        } else {
            LoopAction::Continue
        }
    }
}

/// What the app's crash handler said, named.
fn reason(bytes: &[u8]) -> String {
    let word = |at: usize| {
        bytes
            .get(at..at + 4)
            .and_then(|b| b.try_into().ok())
            .map(u32::from_le_bytes)
    };
    let Some(first) = word(0) else {
        return "crashed".to_owned();
    };
    if cfg!(target_os = "macos") {
        let name = match first {
            1 => "EXC_BAD_ACCESS",
            2 => "EXC_BAD_INSTRUCTION",
            3 => "EXC_ARITHMETIC",
            5 => "EXC_SOFTWARE",
            6 => "EXC_BREAKPOINT",
            10 => "EXC_CRASH",
            11 => "EXC_RESOURCE",
            12 => "EXC_GUARD",
            _ => return format!("exception {first}"),
        };
        name.to_owned()
    } else if cfg!(windows) {
        let name = match first {
            0xC000_0005 => "EXCEPTION_ACCESS_VIOLATION",
            0xC000_001D => "EXCEPTION_ILLEGAL_INSTRUCTION",
            0xC000_0094 => "EXCEPTION_INT_DIVIDE_BY_ZERO",
            0xC000_00FD => "EXCEPTION_STACK_OVERFLOW",
            0xC000_0374 => "STATUS_HEAP_CORRUPTION",
            0xC000_0409 => "STATUS_STACK_BUFFER_OVERRUN",
            0x8000_0003 => "EXCEPTION_BREAKPOINT",
            _ => return format!("exception {first:#010X}"),
        };
        name.to_owned()
    } else {
        let name = match first {
            4 => "SIGILL",
            5 => "SIGTRAP",
            6 => "SIGABRT",
            7 => "SIGBUS",
            8 => "SIGFPE",
            11 => "SIGSEGV",
            _ => return format!("signal {first}"),
        };
        name.to_owned()
    }
}

/// The monitor's socket for this process.
fn socket() -> PathBuf {
    std::env::temp_dir().join(format!("viso-crash-{}.sock", std::process::id()))
}

/// Starts the monitor and attaches the crash handler: `false` when either
/// could not be.
pub(crate) fn start(dir: &Path) -> bool {
    if WATCH.get().is_some() {
        return true;
    }
    let Ok(program) = std::env::current_exe() else {
        return false;
    };
    let socket = socket();
    let mut command = std::process::Command::new(program);
    command
        .env(MONITOR_ENV, &socket)
        .env(DIR_ENV, dir)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW: a console program's monitor opens no console.
        command.creation_flags(0x0800_0000);
    }
    let Ok(child) = command.spawn() else {
        return false;
    };
    let monitor = child.id();
    let started = Instant::now();
    let connected = loop {
        if let Ok(connected) = Client::with_name(SocketName::Path(&socket)) {
            break connected;
        }
        if started.elapsed() > Duration::from_secs(3) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    set_client(connected);
    // SAFETY: the closure runs in a crash's handler: it allocates nothing,
    // only writing to the monitor's socket and waiting for its answer.
    let event = unsafe {
        crash_handler::make_crash_event(move |context: &crash_handler::CrashContext| {
            let Some(client) = client() else {
                return crash_handler::CrashEventResult::Handled(false);
            };
            send_reason(client, context);
            let _ = client.ping();
            crash_handler::CrashEventResult::Handled(client.request_dump(context).is_ok())
        })
    };
    let Ok(handler) = crash_handler::CrashHandler::attach(event) else {
        return false;
    };
    #[cfg(target_os = "linux")]
    handler.set_ptracer(Some(monitor));
    #[cfg(not(target_os = "linux"))]
    let _ = monitor;
    let _ = WATCH.set(Mutex::new(Watch { handler, socket }));
    true
}

/// Tells the monitor what the crash was, from a buffer on the stack.
fn send_reason(client: &Client, context: &crash_handler::CrashContext) {
    #[cfg(target_os = "linux")]
    let reason = context.siginfo.ssi_signo.to_le_bytes();
    #[cfg(target_os = "macos")]
    let reason = context.exception.map_or(0, |e| e.kind).to_le_bytes();
    #[cfg(windows)]
    let reason = (context.exception_code as u32).to_le_bytes();
    let _ = client.send_message(REASON, reason);
}

/// Sends `bytes` of `kind` to the monitor, if there is one.
pub(crate) fn tell(kind: u32, bytes: &[u8]) {
    if let Some(client) = client() {
        let _sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        let _ = client.send_message(kind, bytes);
    }
}

/// Has the monitor write a minidump of this thread for the panic whose
/// report is `id`: whether it was written.
pub(crate) fn dump_panic(id: &str) -> bool {
    let (Some(watch), Some(client)) = (WATCH.get(), client()) else {
        return false;
    };
    let watch = watch.lock().unwrap_or_else(|e| e.into_inner());
    {
        let _sending = SENDING.lock().unwrap_or_else(|e| e.into_inner());
        if client.send_message(PANIC, id.as_bytes()).is_err() {
            return false;
        }
        let _ = client.ping();
    }
    #[cfg(target_os = "linux")]
    let result = watch.handler.simulate_signal(libc::SIGABRT as u32);
    #[cfg(target_os = "macos")]
    let result = crash_handler::CrashEventResult::Handled(watch.handler.simulate_exception(None));
    #[cfg(windows)]
    let result = watch.handler.simulate_exception(None);
    let written = matches!(result, crash_handler::CrashEventResult::Handled(true));
    // A macOS monitor lets go of a client once it has its dump: a run the
    // panic does not end needs a new line to it.
    if cfg!(target_os = "macos")
        && let Ok(again) = Client::with_name(SocketName::Path(&watch.socket))
    {
        set_client(again);
    }
    written
}
