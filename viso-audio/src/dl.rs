//! Libraries opened at run time: a table of entry points, each declared
//! with its C signature and looked up by name. A library without one of the
//! required entry points does not load; an optional one is `None` where the
//! library is too old to have it.

/// Declares a library's entry points and its `load`.
macro_rules! library {
    (
        $(#[$meta:meta])*
        struct $name:ident in $file:literal {
            $($f:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*
        }
        $(optional {
            $($of:ident: fn($($oarg:ty),*) $(-> $oret:ty)?;)*
        })?
    ) => {
        $(#[$meta])*
        // Each field is named for the C symbol it holds.
        #[allow(non_snake_case)]
        struct $name {
            $($f: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
            $($($of: Option<unsafe extern "C" fn($($oarg),*) $(-> $oret)?>,)*)?
        }

        impl $name {
            /// The library, opened once and kept for the life of the
            /// process.
            fn load() -> Option<$name> {
                // SAFETY: the name is NUL-terminated; the handle is never
                // closed.
                let library = unsafe {
                    libc::dlopen(concat!($file, "\0").as_ptr().cast(), libc::RTLD_NOW | libc::RTLD_LOCAL)
                };
                if library.is_null() {
                    return None;
                }
                // SAFETY: lookups in the handle just opened.
                let find = |name: &str| unsafe { libc::dlsym(library, name.as_ptr().cast()) };
                Some($name {
                    $($f: {
                        let symbol = find(concat!(stringify!($f), "\0"));
                        if symbol.is_null() {
                            return None;
                        }
                        // SAFETY: each entry point is declared with the
                        // library's own C signature; a function pointer is
                        // the size of the pointer `dlsym` returns.
                        unsafe {
                            std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(symbol)
                        }
                    },)*
                    $($($of: {
                        let symbol = find(concat!(stringify!($of), "\0"));
                        // SAFETY: as above.
                        (!symbol.is_null()).then(|| unsafe {
                            std::mem::transmute::<*mut std::ffi::c_void, unsafe extern "C" fn($($oarg),*) $(-> $oret)?>(symbol)
                        })
                    },)*)?
                })
            }
        }
    };
}
