//! Linux under X11: Xlib, loaded at run time. Displays are the X screens'
//! root windows, windows the window manager's client list; a capture
//! reads its window with `XGetImage` on a thread of its own, through its
//! own connection, at the rate asked. The pointer is not drawn in. A
//! Wayland session without X has no capture here (its portal hands a
//! PipeWire stream, which this crate does not read).

use std::ffi::{CStr, CString, c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::{
    Capture, CaptureOptions, CaptureSource, Frame, OnFrame, PermissionState, Reply, Running,
    ServiceError, ServiceResult, SourceKind,
};

type Display = c_void;
type Window = c_ulong;

/// The image `XGetImage` hands back, as Xlib lays it out.
#[repr(C)]
struct XImage {
    width: c_int,
    height: c_int,
    xoffset: c_int,
    format: c_int,
    data: *mut c_char,
    byte_order: c_int,
    bitmap_unit: c_int,
    bitmap_bit_order: c_int,
    bitmap_pad: c_int,
    depth: c_int,
    bytes_per_line: c_int,
    bits_per_pixel: c_int,
    red_mask: c_ulong,
    green_mask: c_ulong,
    blue_mask: c_ulong,
    obdata: *mut c_char,
    create_image: *mut c_void,
    destroy_image: unsafe extern "C" fn(*mut XImage) -> c_int,
    get_pixel: *mut c_void,
    put_pixel: *mut c_void,
    sub_image: *mut c_void,
    add_pixel: *mut c_void,
}

#[allow(non_snake_case)]
struct Xlib {
    XOpenDisplay: unsafe extern "C" fn(*const c_char) -> *mut Display,
    XCloseDisplay: unsafe extern "C" fn(*mut Display) -> c_int,
    XScreenCount: unsafe extern "C" fn(*mut Display) -> c_int,
    XRootWindow: unsafe extern "C" fn(*mut Display, c_int) -> Window,
    XDisplayWidth: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    XDisplayHeight: unsafe extern "C" fn(*mut Display, c_int) -> c_int,
    XInternAtom: unsafe extern "C" fn(*mut Display, *const c_char, c_int) -> c_ulong,
    XGetWindowProperty: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut u8,
    ) -> c_int,
    XFree: unsafe extern "C" fn(*mut c_void) -> c_int,
    XFetchName: unsafe extern "C" fn(*mut Display, Window, *mut *mut c_char) -> c_int,
    XGetGeometry: unsafe extern "C" fn(
        *mut Display,
        Window,
        *mut Window,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
    ) -> c_int,
    XGetImage: unsafe extern "C" fn(
        *mut Display,
        Window,
        c_int,
        c_int,
        c_uint,
        c_uint,
        c_ulong,
        c_int,
    ) -> *mut XImage,
    XSetErrorHandler: unsafe extern "C" fn(
        Option<unsafe extern "C" fn(*mut Display, *mut c_void) -> c_int>,
    ) -> *mut c_void,
}

/// Errors on a window that went away are let pass rather than end the
/// process, as Xlib's default handler would.
unsafe extern "C" fn ignore(_: *mut Display, _: *mut c_void) -> c_int {
    0
}

// Each symbol takes the type of the field it fills.
#[allow(clippy::missing_transmute_annotations)]
fn xlib() -> Option<&'static Xlib> {
    static XLIB: OnceLock<Option<Xlib>> = OnceLock::new();
    XLIB.get_or_init(|| {
        // SAFETY: a terminated name; the library stays loaded for good.
        let lib = unsafe { libc::dlopen(c"libX11.so.6".as_ptr(), libc::RTLD_NOW) };
        if lib.is_null() {
            return None;
        }
        macro_rules! sym {
            ($name:ident) => {{
                // SAFETY: the symbol named, of the type the field gives it.
                let p =
                    unsafe { libc::dlsym(lib, concat!(stringify!($name), "\0").as_ptr().cast()) };
                if p.is_null() {
                    return None;
                }
                // SAFETY: as above.
                unsafe { std::mem::transmute::<*mut c_void, _>(p) }
            }};
        }
        let x = Xlib {
            XOpenDisplay: sym!(XOpenDisplay),
            XCloseDisplay: sym!(XCloseDisplay),
            XScreenCount: sym!(XScreenCount),
            XRootWindow: sym!(XRootWindow),
            XDisplayWidth: sym!(XDisplayWidth),
            XDisplayHeight: sym!(XDisplayHeight),
            XInternAtom: sym!(XInternAtom),
            XGetWindowProperty: sym!(XGetWindowProperty),
            XFree: sym!(XFree),
            XFetchName: sym!(XFetchName),
            XGetGeometry: sym!(XGetGeometry),
            XGetImage: sym!(XGetImage),
            XSetErrorHandler: sym!(XSetErrorHandler),
        };
        // SAFETY: installs a handler that does nothing.
        unsafe { (x.XSetErrorHandler)(Some(ignore)) };
        Some(x)
    })
    .as_ref()
}

/// A connection of its own, closed when dropped.
struct Connection {
    x: &'static Xlib,
    display: *mut Display,
}

impl Connection {
    fn open() -> ServiceResult<Self> {
        let x = xlib().ok_or(ServiceError::Unsupported)?;
        // SAFETY: the default display from `DISPLAY`.
        let display = unsafe { (x.XOpenDisplay)(ptr::null()) };
        if display.is_null() {
            return Err(ServiceError::Unsupported);
        }
        Ok(Connection { x, display })
    }

    /// The property `name` of `window` as `count` items of `size` bytes.
    fn property(&self, window: Window, name: &str, kind: c_ulong) -> Option<(Vec<u8>, usize)> {
        let name = CString::new(name).ok()?;
        let (mut actual, mut format, mut count, mut after) = (0, 0, 0, 0);
        let mut data = ptr::null_mut();
        // SAFETY: Xlib on this connection, the data freed after copying.
        unsafe {
            let atom = (self.x.XInternAtom)(self.display, name.as_ptr(), 1);
            if atom == 0 {
                return None;
            }
            let ok = (self.x.XGetWindowProperty)(
                self.display,
                window,
                atom,
                0,
                1 << 16,
                0,
                kind,
                &mut actual,
                &mut format,
                &mut count,
                &mut after,
                &mut data,
            );
            if ok != 0 || data.is_null() {
                return None;
            }
            // Format 32 items are longs in memory.
            let size = match format {
                8 => 1,
                16 => 2,
                32 => std::mem::size_of::<c_long>(),
                _ => 0,
            };
            let bytes = std::slice::from_raw_parts(data, count as usize * size).to_vec();
            (self.x.XFree)(data.cast());
            Some((bytes, size))
        }
    }

    fn name(&self, window: Window) -> String {
        // SAFETY: atoms interned on this connection.
        let utf8 = unsafe { (self.x.XInternAtom)(self.display, c"UTF8_STRING".as_ptr(), 0) };
        if let Some((bytes, _)) = self.property(window, "_NET_WM_NAME", utf8)
            && !bytes.is_empty()
        {
            return String::from_utf8_lossy(&bytes).into_owned();
        }
        let mut name = ptr::null_mut();
        // SAFETY: Xlib allocates the name, freed here.
        unsafe {
            if (self.x.XFetchName)(self.display, window, &mut name) != 0 && !name.is_null() {
                let s = CStr::from_ptr(name).to_string_lossy().into_owned();
                (self.x.XFree)(name.cast());
                return s;
            }
        }
        String::new()
    }

    fn size(&self, window: Window) -> Option<(u32, u32)> {
        let (mut root, mut x, mut y, mut w, mut h, mut border, mut depth) = (0, 0, 0, 0, 0, 0, 0);
        // SAFETY: out-pointers for the call.
        let ok = unsafe {
            (self.x.XGetGeometry)(
                self.display,
                window,
                &mut root,
                &mut x,
                &mut y,
                &mut w,
                &mut h,
                &mut border,
                &mut depth,
            )
        };
        (ok != 0).then_some((w, h))
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        // SAFETY: the connection opened in `open`, closed once.
        unsafe { (self.x.XCloseDisplay)(self.display) };
    }
}

// SAFETY: a connection is used by one thread at a time: the lister's, or
// the capture thread it moves to.
unsafe impl Send for Connection {}

const XA_WINDOW: c_ulong = 33;

pub(crate) fn sources() -> Reply<Vec<CaptureSource>> {
    let c = match Connection::open() {
        Ok(c) => c,
        Err(e) => return Reply::err(e),
    };
    let mut out = Vec::new();
    // SAFETY: plain queries on the connection.
    let screens = unsafe { (c.x.XScreenCount)(c.display) };
    for s in 0..screens {
        // SAFETY: as above, for a screen that exists.
        let (root, w, h) = unsafe {
            (
                (c.x.XRootWindow)(c.display, s),
                (c.x.XDisplayWidth)(c.display, s),
                (c.x.XDisplayHeight)(c.display, s),
            )
        };
        out.push(CaptureSource {
            id: format!("x11:{root}"),
            name: format!("Screen {}", s + 1),
            kind: SourceKind::Display,
            width: w.max(0) as u32,
            height: h.max(0) as u32,
        });
        if let Some((bytes, size)) = c.property(root, "_NET_CLIENT_LIST", XA_WINDOW) {
            for item in bytes.chunks_exact(size) {
                let mut id = [0u8; 8];
                id[..size].copy_from_slice(item);
                let window = u64::from_ne_bytes(id) as Window;
                let Some((w, h)) = c.size(window) else {
                    continue;
                };
                out.push(CaptureSource {
                    id: format!("x11:{window}"),
                    name: c.name(window),
                    kind: SourceKind::Window,
                    width: w,
                    height: h,
                });
            }
        }
    }
    Reply::ready(Ok(out))
}

struct Reader {
    stop: Arc<AtomicBool>,
    error: Arc<Mutex<Option<ServiceError>>>,
    thread: Option<JoinHandle<()>>,
}

impl Running for Reader {
    fn error(&self) -> Option<ServiceError> {
        self.error.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(crate) fn start(
    source: &CaptureSource,
    options: CaptureOptions,
    mut on_frame: OnFrame,
) -> ServiceResult<Capture> {
    let window: Window = source
        .id
        .strip_prefix("x11:")
        .and_then(|w| w.parse().ok())
        .ok_or_else(|| ServiceError::Failed("not an X11 source".into()))?;
    let c = Connection::open()?;
    let stop = Arc::new(AtomicBool::new(false));
    let error = Arc::new(Mutex::new(None));
    let (halt, fail) = (Arc::clone(&stop), Arc::clone(&error));
    let interval = Duration::from_secs_f64(1.0 / f64::from(options.frame_rate.max(1)));
    let thread = std::thread::Builder::new()
        .name("viso-screen-capture".into())
        .spawn(move || {
            let mut scratch = Vec::new();
            while !halt.load(Ordering::Relaxed) {
                let began = Instant::now();
                let Some((w, h)) = c.size(window) else {
                    *fail.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some(ServiceError::Failed("the window is gone".into()));
                    return;
                };
                // SAFETY: the image Xlib makes for the call, read while
                // held and destroyed through its own function.
                unsafe {
                    let image = (c.x.XGetImage)(c.display, window, 0, 0, w, h, !0, 2);
                    if let Some(img) = image.as_mut()
                        && img.bits_per_pixel == 32
                        && !img.data.is_null()
                    {
                        let stride = img.bytes_per_line as usize;
                        let len = stride * img.height as usize;
                        let pixels = std::slice::from_raw_parts_mut(img.data.cast::<u8>(), len);
                        for row in pixels.chunks_exact_mut(stride) {
                            for px in row[..img.width as usize * 4].as_chunks_mut::<4>().0 {
                                px[3] = 0xff;
                            }
                        }
                        crate::hand(
                            &Frame {
                                width: img.width as u32,
                                height: img.height as u32,
                                stride,
                                pixels,
                                time_ns: crate::now_ns(),
                            },
                            &options,
                            &mut scratch,
                            &mut on_frame,
                        );
                    }
                    if !image.is_null() {
                        ((*image).destroy_image)(image);
                    }
                }
                if let Some(rest) = interval.checked_sub(began.elapsed()) {
                    std::thread::sleep(rest);
                }
            }
        })
        .map_err(|e| ServiceError::Failed(e.to_string()))?;
    Ok(Capture::new(Reader {
        stop,
        error,
        thread: Some(thread),
    }))
}

pub(crate) fn permission() -> PermissionState {
    if xlib().is_some() && std::env::var_os("DISPLAY").is_some() {
        PermissionState::Granted
    } else {
        PermissionState::Denied
    }
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    Reply::ready(Ok(permission()))
}
