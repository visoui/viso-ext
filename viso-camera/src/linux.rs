//! Cameras on Linux and the BSDs: GStreamer's device providers — V4L2,
//! PipeWire, libcamera — listed through a device monitor, the chosen one's
//! source element opened to read its modes, and played through the
//! framework's GStreamer sink path ([`viso_media::gstreamer_live`]): in its
//! mode nearest the request, raw where it has that mode so, else JPEG
//! decoded.
//!
//! The libraries are opened on first use, so a program runs where GStreamer
//! is not installed and only lists no camera.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;

use viso_media::{CameraFacing, CameraInfo, CameraRequest, LiveSource, VideoError};

use viso_common::{PermissionState, Reply};

use crate::mode::{self, CameraMode};

type GstElement = c_void;
type GstCaps = c_void;
type GstStructure = c_void;
type GstPad = c_void;
type GstDevice = c_void;
type GstDeviceMonitor = c_void;

/// `GList`.
#[repr(C)]
struct List {
    data: *mut c_void,
    next: *mut List,
    prev: *mut List,
}

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

const STATE_READY: c_uint = 2;

/// The entry points used, out of the libraries opened once for the process
/// and never closed.
struct Gst {
    element_set_state: unsafe extern "C" fn(*mut GstElement, c_uint) -> c_int,
    element_get_static_pad: unsafe extern "C" fn(*mut GstElement, *const c_char) -> *mut GstPad,
    pad_query_caps: unsafe extern "C" fn(*mut GstPad, *mut GstCaps) -> *mut GstCaps,
    object_unref: unsafe extern "C" fn(*mut c_void),
    mini_object_unref: unsafe extern "C" fn(*mut c_void),
    caps_get_size: unsafe extern "C" fn(*mut GstCaps) -> c_uint,
    caps_get_structure: unsafe extern "C" fn(*mut GstCaps, c_uint) -> *mut GstStructure,
    structure_get_name: unsafe extern "C" fn(*mut GstStructure) -> *const c_char,
    structure_get_int: unsafe extern "C" fn(*mut GstStructure, *const c_char, *mut c_int) -> c_int,
    structure_get_fraction:
        unsafe extern "C" fn(*mut GstStructure, *const c_char, *mut c_int, *mut c_int) -> c_int,
    structure_get_string: unsafe extern "C" fn(*mut GstStructure, *const c_char) -> *const c_char,
    structure_copy: unsafe extern "C" fn(*mut GstStructure) -> *mut GstStructure,
    structure_free: unsafe extern "C" fn(*mut GstStructure),
    structure_fixate_field_nearest_int:
        unsafe extern "C" fn(*mut GstStructure, *const c_char, c_int) -> c_int,
    structure_fixate_field_nearest_fraction:
        unsafe extern "C" fn(*mut GstStructure, *const c_char, c_int, c_int) -> c_int,
    device_monitor_new: unsafe extern "C" fn() -> *mut GstDeviceMonitor,
    device_monitor_add_filter:
        unsafe extern "C" fn(*mut GstDeviceMonitor, *const c_char, *mut GstCaps) -> c_uint,
    device_monitor_get_devices: unsafe extern "C" fn(*mut GstDeviceMonitor) -> *mut List,
    device_get_display_name: unsafe extern "C" fn(*mut GstDevice) -> *mut c_char,
    device_get_properties: unsafe extern "C" fn(*mut GstDevice) -> *mut GstStructure,
    device_create_element: unsafe extern "C" fn(*mut GstDevice, *const c_char) -> *mut GstElement,
    list_free: unsafe extern "C" fn(*mut List),
    free: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: the table holds plain function pointers into libraries that stay
// loaded for the life of the process; GStreamer's calls are thread-safe.
unsafe impl Send for Gst {}
// SAFETY: as above; the table is never written after it is filled.
unsafe impl Sync for Gst {}

/// The process's GStreamer, opened and initialised on first use; `None`
/// where it is not installed or does not start.
fn gst() -> Option<&'static Gst> {
    static GST: OnceLock<Option<Gst>> = OnceLock::new();
    GST.get_or_init(Gst::load).as_ref()
}

/// An opened library's handle, never closed: the library stays loaded for
/// as long as the process runs.
struct Library(*mut c_void);

impl Library {
    fn open(name: &CStr) -> Option<Library> {
        // SAFETY: `name` is a NUL-terminated library name; the handle is
        // kept for the life of the process.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then_some(Library(handle))
    }

    /// The entry point `name`, as the function pointer type `F` the caller
    /// declares it to be.
    ///
    /// # Safety
    ///
    /// `F` is a function pointer type matching the symbol's C signature.
    unsafe fn get<F: Copy>(&self, name: &CStr) -> Option<F> {
        // SAFETY: a lookup in a handle `open` returned.
        let symbol = unsafe { libc::dlsym(self.0, name.as_ptr()) };
        if symbol.is_null() {
            return None;
        }
        debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
        // SAFETY: the caller names the symbol's own signature; a function
        // pointer is the size of the data pointer `dlsym` returns.
        Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&symbol) })
    }
}

impl Gst {
    fn load() -> Option<Gst> {
        let gst = Library::open(c"libgstreamer-1.0.so.0")?;
        let glib = Library::open(c"libglib-2.0.so.0")?;
        // SAFETY: each symbol is given its C signature from the GStreamer and
        // GLib headers.
        let table = unsafe {
            Gst {
                element_set_state: gst.get(c"gst_element_set_state")?,
                element_get_static_pad: gst.get(c"gst_element_get_static_pad")?,
                pad_query_caps: gst.get(c"gst_pad_query_caps")?,
                object_unref: gst.get(c"gst_object_unref")?,
                mini_object_unref: gst.get(c"gst_mini_object_unref")?,
                caps_get_size: gst.get(c"gst_caps_get_size")?,
                caps_get_structure: gst.get(c"gst_caps_get_structure")?,
                structure_get_name: gst.get(c"gst_structure_get_name")?,
                structure_get_int: gst.get(c"gst_structure_get_int")?,
                structure_get_fraction: gst.get(c"gst_structure_get_fraction")?,
                structure_get_string: gst.get(c"gst_structure_get_string")?,
                structure_copy: gst.get(c"gst_structure_copy")?,
                structure_free: gst.get(c"gst_structure_free")?,
                structure_fixate_field_nearest_int: gst
                    .get(c"gst_structure_fixate_field_nearest_int")?,
                structure_fixate_field_nearest_fraction: gst
                    .get(c"gst_structure_fixate_field_nearest_fraction")?,
                device_monitor_new: gst.get(c"gst_device_monitor_new")?,
                device_monitor_add_filter: gst.get(c"gst_device_monitor_add_filter")?,
                device_monitor_get_devices: gst.get(c"gst_device_monitor_get_devices")?,
                device_get_display_name: gst.get(c"gst_device_get_display_name")?,
                device_get_properties: gst.get(c"gst_device_get_properties")?,
                device_create_element: gst.get(c"gst_device_create_element")?,
                list_free: glib.get(c"g_list_free")?,
                free: glib.get(c"g_free")?,
            }
        };
        // SAFETY: the C signatures of `gst_init_check` and `g_error_free`;
        // GStreamer starts once whoever calls first, and an error, if any,
        // is freed.
        unsafe {
            let init: unsafe extern "C" fn(*mut c_int, *mut c_void, *mut *mut GError) -> c_int =
                gst.get(c"gst_init_check")?;
            let error_free: unsafe extern "C" fn(*mut GError) = glib.get(c"g_error_free")?;
            let mut error = ptr::null_mut();
            let started = init(ptr::null_mut(), ptr::null_mut(), &mut error) != 0;
            if !error.is_null() {
                error_free(error);
            }
            started.then_some(table)
        }
    }
}

/// Opens the camera `request` chooses, in its mode nearest the request.
pub(crate) fn open(request: &CameraRequest) -> Result<Box<dyn LiveSource>, VideoError> {
    let gst = gst().ok_or(VideoError::Unsupported)?;
    let devices = Devices::list(gst);
    let infos: Vec<CameraInfo> = devices.0.iter().map(|(info, _)| info.clone()).collect();
    let info = mode::chosen(&infos, &request.camera)
        .ok_or_else(|| VideoError::Open("no such camera".to_owned()))?
        .clone();
    let device = devices.0.iter().find(|(i, _)| *i == info).map(|(_, d)| *d);
    // SAFETY: a device of the list, alive while it is; the element made of
    // it is handed to the player.
    let source = unsafe {
        device.map_or(ptr::null_mut(), |d| {
            (gst.device_create_element)(d, ptr::null())
        })
    };
    drop(devices);
    if source.is_null() {
        return Err(VideoError::Open("the camera has no source".to_owned()));
    }
    // SAFETY: the source was just made.
    let modes = unsafe { modes_of(gst, source, request) };
    let caps = match preferred(&modes, request).map(|i| &modes[i]) {
        Some(m) => format!(
            "{},width={},height={},framerate={}/{}",
            if m.jpeg { "image/jpeg" } else { "video/x-raw" },
            m.mode.width,
            m.mode.height,
            m.rate.0,
            m.rate.1
        ),
        // A source that says nothing of its modes negotiates its own.
        None => "video/x-raw".to_owned(),
    };
    // SAFETY: the source is handed over; where the player could not take
    // it, it is released here.
    unsafe {
        viso_media::gstreamer_live(source.cast(), &caps, Some(info.facing)).inspect_err(|e| {
            if *e == VideoError::Unsupported {
                (gst.object_unref)(source);
            }
        })
    }
}

/// The cameras GStreamer lists; none where it is not installed.
pub(crate) fn cameras() -> Vec<CameraInfo> {
    gst().map_or_else(Vec::new, |gst| {
        Devices::list(gst)
            .0
            .iter()
            .map(|(info, _)| info.clone())
            .collect()
    })
}

/// The cameras GStreamer's device providers list — V4L2, PipeWire,
/// libcamera — and the devices, released when dropped.
struct Devices(Vec<(CameraInfo, *mut GstDevice)>, &'static Gst);

impl Devices {
    fn list(gst: &'static Gst) -> Devices {
        let mut out = Vec::new();
        // SAFETY: the monitor and the list are made here and released once;
        // each device's reference is kept, its name and properties read and
        // freed.
        unsafe {
            let monitor = (gst.device_monitor_new)();
            if monitor.is_null() {
                return Devices(out, gst);
            }
            (gst.device_monitor_add_filter)(monitor, c"Video/Source".as_ptr(), ptr::null_mut());
            let list = (gst.device_monitor_get_devices)(monitor);
            let mut at = list;
            while let Some(node) = at.as_ref() {
                let device = node.data;
                at = node.next;
                if device.is_null() {
                    continue;
                }
                let name = (gst.device_get_display_name)(device);
                let name_text = if name.is_null() {
                    String::new()
                } else {
                    let text = CStr::from_ptr(name).to_string_lossy().into_owned();
                    (gst.free)(name.cast());
                    text
                };
                let properties = (gst.device_get_properties)(device);
                let text = |key: &CStr| {
                    if properties.is_null() {
                        return None;
                    }
                    let value = (gst.structure_get_string)(properties, key.as_ptr());
                    (!value.is_null()).then(|| CStr::from_ptr(value).to_string_lossy().into_owned())
                };
                let id = text(c"device.path")
                    .or_else(|| text(c"api.v4l2.path"))
                    .or_else(|| text(c"object.serial"))
                    .unwrap_or_else(|| name_text.clone());
                let facing = facing_of(text(c"api.libcamera.location").as_deref(), &name_text);
                if !properties.is_null() {
                    (gst.structure_free)(properties);
                }
                out.push((
                    CameraInfo {
                        id,
                        name: name_text,
                        facing,
                    },
                    device,
                ));
            }
            (gst.list_free)(list);
            (gst.object_unref)(monitor);
        }
        Devices(out, gst)
    }
}

impl Drop for Devices {
    fn drop(&mut self) {
        for (_, device) in self.0.drain(..) {
            // SAFETY: the list's reference to each device, released once.
            unsafe { (self.1.object_unref)(device) };
        }
    }
}

/// A mode a camera source captures in, as its caps name it.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Captured {
    mode: CameraMode,
    /// In JPEG rather than raw.
    jpeg: bool,
    /// The rate as the caps name it.
    rate: (c_int, c_int),
}

/// The modes `source` says it captures in once opened, each of its caps'
/// sizes at the rate nearest the one asked and at its fastest; none where it
/// says nothing.
///
/// # Safety
///
/// `source` is a live source element.
unsafe fn modes_of(gst: &Gst, source: *mut GstElement, request: &CameraRequest) -> Vec<Captured> {
    let mut out = Vec::new();
    // SAFETY: the source is opened to know its modes; its pad and caps are
    // references released once, each structure read through a copy fixated
    // and freed.
    unsafe {
        (gst.element_set_state)(source, STATE_READY);
        let pad = (gst.element_get_static_pad)(source, c"src".as_ptr());
        if pad.is_null() {
            return out;
        }
        let caps = (gst.pad_query_caps)(pad, ptr::null_mut());
        (gst.object_unref)(pad);
        if caps.is_null() {
            return out;
        }
        let side = |v: u32| c_int::try_from(v.max(1)).unwrap_or(c_int::MAX);
        let (w, h) = (side(request.width), side(request.height));
        for i in 0..(gst.caps_get_size)(caps) {
            let structure = (gst.caps_get_structure)(caps, i);
            let name = CStr::from_ptr((gst.structure_get_name)(structure));
            let jpeg = match name.to_bytes() {
                b"video/x-raw" => false,
                b"image/jpeg" => true,
                _ => continue,
            };
            for rate in [side(request.frame_rate), 1000] {
                let fixed = (gst.structure_copy)(structure);
                (gst.structure_fixate_field_nearest_int)(fixed, c"width".as_ptr(), w);
                (gst.structure_fixate_field_nearest_int)(fixed, c"height".as_ptr(), h);
                (gst.structure_fixate_field_nearest_fraction)(
                    fixed,
                    c"framerate".as_ptr(),
                    rate,
                    1,
                );
                let (mut width, mut height, mut n, mut d) = (0, 0, 0, 0);
                let read = (gst.structure_get_int)(fixed, c"width".as_ptr(), &mut width) != 0
                    && (gst.structure_get_int)(fixed, c"height".as_ptr(), &mut height) != 0
                    && (gst.structure_get_fraction)(fixed, c"framerate".as_ptr(), &mut n, &mut d)
                        != 0;
                (gst.structure_free)(fixed);
                if read && width > 0 && height > 0 && n > 0 && d > 0 {
                    let captured = Captured {
                        mode: CameraMode {
                            width: width as u32,
                            height: height as u32,
                            frame_rate: f64::from(n) / f64::from(d),
                        },
                        jpeg,
                        rate: (n, d),
                    };
                    if !out.contains(&captured) {
                        out.push(captured);
                    }
                }
            }
        }
        (gst.mini_object_unref)(caps.cast());
    }
    out
}

/// The mode of `modes` nearest what `request` wants, raw rather than JPEG
/// where the source has it both ways: raw costs no decoding.
fn preferred(modes: &[Captured], request: &CameraRequest) -> Option<usize> {
    let plain: Vec<_> = modes.iter().map(|m| m.mode).collect();
    let near = mode::nearest_mode(&plain, request)?;
    let mode = plain[near];
    let same = |m: &Captured| {
        (m.mode.width, m.mode.height) == (mode.width, mode.height)
            && (m.mode.frame_rate - mode.frame_rate).abs() < 0.01
    };
    modes.iter().position(|m| same(m) && !m.jpeg).or(Some(near))
}

/// Which way a camera faces, as libcamera says, else as its name does: a
/// laptop's own is integrated in its lid, toward the user.
fn facing_of(location: Option<&str>, name: &str) -> CameraFacing {
    match location {
        Some("front") => CameraFacing::Front,
        Some("back") => CameraFacing::Back,
        Some(_) => CameraFacing::External,
        None => mode::facing_by_name(name),
    }
}

/// The desktop does not ask for the cameras: a device the user may not
/// open, or a sandbox's refusal, shows as the camera failing to open.
pub(crate) fn permission() -> Reply<PermissionState> {
    Reply::ready(Ok(PermissionState::Granted))
}

pub(crate) fn request_permission() -> Reply<PermissionState> {
    permission()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_camera_takes_its_nearest_mode_raw_where_it_has_it_so() {
        let mode = |width, height, rate: c_int, jpeg| Captured {
            mode: CameraMode {
                width,
                height,
                frame_rate: f64::from(rate),
            },
            jpeg,
            rate: (rate, 1),
        };
        let modes = [
            mode(1920, 1080, 30, true),
            mode(1920, 1080, 5, false),
            mode(1280, 720, 30, true),
            mode(1280, 720, 10, false),
            mode(1280, 720, 30, false),
        ];
        let request = CameraRequest::default();
        assert_eq!(preferred(&modes, &request), Some(4), "raw at the same mode");
        let large = CameraRequest {
            width: 1920,
            height: 1080,
            ..request
        };
        assert_eq!(
            preferred(&modes, &large),
            Some(0),
            "JPEG keeps up, raw does not"
        );
        assert_eq!(preferred(&[], &large), None);
    }

    #[test]
    fn a_camera_faces_where_libcamera_or_its_name_says() {
        assert_eq!(facing_of(Some("back"), "x"), CameraFacing::Back);
        assert_eq!(facing_of(Some("front"), "x"), CameraFacing::Front);
        assert_eq!(
            facing_of(None, "Integrated Camera: Integrated C"),
            CameraFacing::Front
        );
        assert_eq!(
            facing_of(None, "HD Pro Webcam C920"),
            CameraFacing::External
        );
    }
}
