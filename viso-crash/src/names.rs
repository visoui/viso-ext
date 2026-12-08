//! The names of what ended a run: signals and Mach exceptions.

/// A signal's name, as this system numbers them: `SIGSEGV`.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "ios",
    all(test, unix)
))]
pub(crate) fn signal(number: i32) -> String {
    let name = match number {
        libc::SIGILL => "SIGILL",
        libc::SIGTRAP => "SIGTRAP",
        libc::SIGABRT => "SIGABRT",
        libc::SIGBUS => "SIGBUS",
        libc::SIGFPE => "SIGFPE",
        libc::SIGKILL => "SIGKILL",
        libc::SIGSEGV => "SIGSEGV",
        libc::SIGSYS => "SIGSYS",
        libc::SIGPIPE => "SIGPIPE",
        libc::SIGTERM => "SIGTERM",
        _ => return format!("signal {number}"),
    };
    name.to_owned()
}

/// A Mach exception's name: `EXC_BAD_ACCESS`.
#[cfg(any(target_vendor = "apple", all(test, unix)))]
pub(crate) fn mach_exception(kind: i64) -> String {
    let name = match kind {
        1 => "EXC_BAD_ACCESS",
        2 => "EXC_BAD_INSTRUCTION",
        3 => "EXC_ARITHMETIC",
        4 => "EXC_EMULATION",
        5 => "EXC_SOFTWARE",
        6 => "EXC_BREAKPOINT",
        10 => "EXC_CRASH",
        11 => "EXC_RESOURCE",
        12 => "EXC_GUARD",
        13 => "EXC_CORPSE_NOTIFY",
        _ => return format!("exception {kind}"),
    };
    name.to_owned()
}
