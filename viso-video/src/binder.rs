//! Android's binder thread pool, which a codec's buffers come back on: an
//! app's is running already, a bare native program (a test) has none, and
//! its codecs then never return a buffer.

use std::ffi::c_void;

/// Starts the process's binder thread pool, once, where the platform lets
/// this side reach it (outside the NDK's stable surface, so found at run
/// time); starting an app's again does nothing.
pub(crate) fn start_pool() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        // SAFETY: the library is opened by a NUL-terminated name and never
        // closed; the symbol, where found, has the C signature `void(void)`.
        unsafe {
            let lib = libc::dlopen(c"libbinder_ndk.so".as_ptr(), libc::RTLD_NOW);
            if lib.is_null() {
                return;
            }
            let start = libc::dlsym(lib, c"ABinderProcess_startThreadPool".as_ptr());
            if !start.is_null() {
                let start: unsafe extern "C" fn() = std::mem::transmute::<*mut c_void, _>(start);
                start();
            }
        }
    });
}
