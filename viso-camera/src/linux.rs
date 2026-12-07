//! Cameras on Linux and the BSDs: GStreamer's device providers — V4L2,
//! PipeWire, libcamera — listed through a device monitor, the chosen one's
//! source element opened to read its modes, and played through the
//! framework's GStreamer sink path ([`viso_media::gstreamer_live`]): in its
//! mode nearest the request, raw where it has that mode so, else JPEG
//! decoded. While it plays and a tap listens, each picture the player's
//! sink takes is mapped for the taps, on GStreamer's streaming thread.
//!
//! The libraries are opened on first use, so a program runs where GStreamer
//! is not installed and only lists no camera.

use std::ffi::{CStr, c_char, c_int, c_uint, c_ulong, c_void};
use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use viso_media::{
    CameraFacing, CameraInfo, CameraRequest, Frame, LiveSource, VideoError, VideoEvent, YuvMatrix,
};

use viso_common::{PermissionState, Reply};

use crate::mode::{self, CameraMode};
use crate::tap::{self, TapFrame, TapPixels};

type GstElement = c_void;
type GstCaps = c_void;
type GstStructure = c_void;
type GstPad = c_void;
type GstDevice = c_void;
type GstDeviceMonitor = c_void;
type GstBuffer = c_void;
type GstPadProbeInfo = c_void;

/// `GstPadProbeCallback`.
type ProbeCallback = unsafe extern "C" fn(*mut GstPad, *mut GstPadProbeInfo, *mut c_void) -> c_int;
/// `GDestroyNotify`.
type DestroyNotify = unsafe extern "C" fn(*mut c_void);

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

/// `GstMapInfo`.
#[repr(C)]
struct MapInfo {
    memory: *mut c_void,
    flags: c_uint,
    data: *mut u8,
    size: usize,
    maxsize: usize,
    user_data: [*mut c_void; 4],
    reserved: [*mut c_void; 4],
}

/// The head of `GstVideoMeta`: where a buffer's planes lie.
#[repr(C)]
struct VideoMeta {
    flags: c_uint,
    info: *const c_void,
    buffer: *mut c_void,
    frame_flags: c_uint,
    format: c_int,
    id: c_int,
    width: c_uint,
    height: c_uint,
    n_planes: c_uint,
    offset: [usize; 4],
    stride: [c_int; 4],
}

const STATE_READY: c_uint = 2;
const MAP_READ: c_uint = 1 << 0;
/// `GST_PAD_PROBE_TYPE_BUFFER`.
const PROBE_BUFFER: c_uint = 1 << 4;
const PROBE_OK: c_int = 1;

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
    pad_get_peer: unsafe extern "C" fn(*mut GstPad) -> *mut GstPad,
    pad_get_parent_element: unsafe extern "C" fn(*mut GstPad) -> *mut GstElement,
    pad_get_current_caps: unsafe extern "C" fn(*mut GstPad) -> *mut GstCaps,
    pad_add_probe: unsafe extern "C" fn(
        *mut GstPad,
        c_uint,
        ProbeCallback,
        *mut c_void,
        Option<DestroyNotify>,
    ) -> c_ulong,
    pad_probe_info_get_buffer: unsafe extern "C" fn(*mut GstPadProbeInfo) -> *mut GstBuffer,
    buffer_map: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo, c_uint) -> c_int,
    buffer_unmap: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo),
    /// From `libgstvideo-1.0`, where it is installed.
    buffer_get_video_meta: Option<unsafe extern "C" fn(*mut GstBuffer) -> *mut VideoMeta>,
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
        let video = Library::open(c"libgstvideo-1.0.so.0");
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
                pad_get_peer: gst.get(c"gst_pad_get_peer")?,
                pad_get_parent_element: gst.get(c"gst_pad_get_parent_element")?,
                pad_get_current_caps: gst.get(c"gst_pad_get_current_caps")?,
                pad_add_probe: gst.get(c"gst_pad_add_probe")?,
                pad_probe_info_get_buffer: gst.get(c"gst_pad_probe_info_get_buffer")?,
                buffer_map: gst.get(c"gst_buffer_map")?,
                buffer_unmap: gst.get(c"gst_buffer_unmap")?,
                buffer_get_video_meta: video
                    .as_ref()
                    .and_then(|video| video.get(c"gst_buffer_get_video_meta")),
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
    // it, it is released here. Taken, it lies in the player's pipeline,
    // which keeps it while the player is held here.
    let live = unsafe {
        viso_media::gstreamer_live(source.cast(), &caps, Some(info.facing)).inspect_err(|e| {
            if *e == VideoError::Unsupported {
                (gst.object_unref)(source);
            }
        })?
    };
    let playing = Arc::new(AtomicBool::new(false));
    // SAFETY: as above.
    unsafe {
        listen(
            gst,
            source,
            Probe {
                facing: info.facing,
                playing: Arc::clone(&playing),
            },
        )
    };
    Ok(Box::new(Tapped { live, playing }))
}

/// A camera's player, telling the probe on its sink whether it plays.
struct Tapped {
    live: Box<dyn LiveSource>,
    playing: Arc<AtomicBool>,
}

impl LiveSource for Tapped {
    fn poll(&mut self) -> Option<VideoEvent> {
        self.live.poll()
    }

    fn frame(&mut self) -> Option<Frame<'_>> {
        self.live.frame()
    }

    fn play(&mut self) {
        self.playing.store(true, Ordering::Relaxed);
        self.live.play();
    }

    fn pause(&mut self) {
        self.playing.store(false, Ordering::Relaxed);
        self.live.pause();
    }

    fn is_playing(&self) -> bool {
        self.live.is_playing()
    }
}

impl Drop for Tapped {
    fn drop(&mut self) {
        self.playing.store(false, Ordering::Relaxed);
    }
}

/// What a probe on a camera's sink knows: which way the camera faces, and
/// whether it plays.
struct Probe {
    facing: CameraFacing,
    playing: Arc<AtomicBool>,
}

/// Puts `probe` on the pad of the sink at the end of the chain `source`
/// starts, which sees each picture the player takes, converted.
///
/// # Safety
///
/// `source` is a live element linked down to a sink.
unsafe fn listen(gst: &Gst, source: *mut GstElement, probe: Probe) {
    /// Frees the probe's state with the probe.
    unsafe extern "C" fn release(probe: *mut c_void) {
        // SAFETY: the box handed over with the probe, freed once, as it goes.
        drop(unsafe { Box::from_raw(probe.cast::<Probe>()) });
    }
    // SAFETY: the caller's source; each pad and element along the chain is
    // a reference of this call's, released once; the last pad is the sink's,
    // which takes the probe and frees its state with it.
    unsafe {
        let mut pad = (gst.element_get_static_pad)(source, c"src".as_ptr());
        let mut last: *mut GstPad = ptr::null_mut();
        while !pad.is_null() {
            let peer = (gst.pad_get_peer)(pad);
            (gst.object_unref)(pad);
            pad = ptr::null_mut();
            if peer.is_null() {
                break;
            }
            if !last.is_null() {
                (gst.object_unref)(last);
            }
            last = peer;
            let element = (gst.pad_get_parent_element)(peer);
            if !element.is_null() {
                pad = (gst.element_get_static_pad)(element, c"src".as_ptr());
                (gst.object_unref)(element);
            }
        }
        if last.is_null() {
            return;
        }
        let state = Box::into_raw(Box::new(probe)).cast();
        (gst.pad_add_probe)(last, PROBE_BUFFER, on_buffer, state, Some(release));
        (gst.object_unref)(last);
    }
}

/// A buffer reaching the sink: mapped for the taps while the camera plays
/// and a tap listens.
unsafe extern "C" fn on_buffer(
    pad: *mut GstPad,
    info: *mut GstPadProbeInfo,
    probe: *mut c_void,
) -> c_int {
    // SAFETY: the state the probe was put on with, alive while it is.
    let probe = unsafe { &*probe.cast::<Probe>() };
    if probe.playing.load(Ordering::Relaxed)
        && tap::tapping()
        && let Some(gst) = gst()
    {
        // SAFETY: the pad and the probe's info, live for the call.
        unsafe {
            hand(
                gst,
                pad,
                (gst.pad_probe_info_get_buffer)(info),
                probe.facing,
            )
        };
    }
    PROBE_OK
}

/// What a sink's caps say of its pictures: their size, and NV12's
/// encoding, else BGRA; `None` for pictures in other texels.
struct Shape {
    width: u32,
    height: u32,
    nv12: Option<(YuvMatrix, bool)>,
}

impl Shape {
    /// # Safety
    ///
    /// `caps` is live caps.
    unsafe fn of(gst: &Gst, caps: *mut GstCaps) -> Option<Shape> {
        // SAFETY: the caller's caps, read into locals.
        unsafe {
            let structure = (gst.caps_get_structure)(caps, 0);
            let (mut width, mut height) = (0, 0);
            if structure.is_null()
                || (gst.structure_get_int)(structure, c"width".as_ptr(), &mut width) == 0
                || (gst.structure_get_int)(structure, c"height".as_ptr(), &mut height) == 0
                || width <= 0
                || height <= 0
            {
                return None;
            }
            let text = |name: &CStr| {
                let value = (gst.structure_get_string)(structure, name.as_ptr());
                (!value.is_null()).then(|| CStr::from_ptr(value).to_bytes())
            };
            let nv12 = match text(c"format")? {
                b"NV12" => true,
                b"BGRA" => false,
                // Linear NV12 in a dma-buf, as the sink asks for.
                b"DMA_DRM"
                    if matches!(
                        text(c"drm-format"),
                        Some(b"NV12" | b"NV12:0x0000000000000000")
                    ) =>
                {
                    true
                }
                _ => return None,
            };
            Some(Shape {
                width: width as u32,
                height: height as u32,
                nv12: nv12.then(|| colors(text(c"colorimetry"), height as u32)),
            })
        }
    }
}

/// The matrix and range the caps' `colorimetry` names, for a picture
/// `height` rows tall where it names none.
fn colors(colorimetry: Option<&[u8]>, height: u32) -> (YuvMatrix, bool) {
    let by_height = if height >= 720 {
        YuvMatrix::Bt709
    } else {
        YuvMatrix::Bt601
    };
    match colorimetry {
        Some(b"bt601" | b"smpte170m") => (YuvMatrix::Bt601, false),
        Some(b"bt709" | b"smpte240m") => (YuvMatrix::Bt709, false),
        Some(b"bt2020" | b"bt2020-10" | b"bt2100-pq" | b"bt2100-hlg") => (YuvMatrix::Bt2020, false),
        Some(b"jpeg") => (YuvMatrix::Bt601, true),
        // Range, matrix, transfer and primaries by number.
        Some(fields) => {
            let mut parts = fields.split(|&b| b == b':');
            let (range, matrix) = (parts.next(), parts.next());
            let matrix = match matrix {
                Some(b"3" | b"5") => YuvMatrix::Bt709,
                Some(b"4") => YuvMatrix::Bt601,
                Some(b"6") => YuvMatrix::Bt2020,
                _ => by_height,
            };
            (matrix, range == Some(b"1"))
        }
        None => (by_height, false),
    }
}

/// Lends the taps the picture in `buffer`, as the caps of `pad` say it is
/// laid out: mapped for reading while they look.
///
/// # Safety
///
/// `pad` is a live pad, and `buffer` null or a buffer reaching it.
unsafe fn hand(gst: &Gst, pad: *mut GstPad, buffer: *mut GstBuffer, facing: CameraFacing) {
    if buffer.is_null() {
        return;
    }
    let time = tap::now();
    // SAFETY: the caller's pad and buffer; the caps are a reference
    // released once read; the buffer is mapped for reading around the reads
    // of its bytes, its metadata read in place.
    unsafe {
        let caps = (gst.pad_get_current_caps)(pad);
        if caps.is_null() {
            return;
        }
        let shape = Shape::of(gst, caps);
        (gst.mini_object_unref)(caps);
        let Some(shape) = shape else {
            return;
        };
        let (width, height) = (shape.width as usize, shape.height as usize);
        let planes = if shape.nv12.is_some() { 2 } else { 1 };
        let (offsets, strides) = match gst
            .buffer_get_video_meta
            .and_then(|get| get(buffer).as_ref())
        {
            Some(meta) => {
                if (meta.n_planes as usize) < planes
                    || meta.stride[..planes].iter().any(|&s| s <= 0)
                {
                    return;
                }
                (
                    [meta.offset[0], meta.offset[1]],
                    [meta.stride[0] as usize, meta.stride[1].max(0) as usize],
                )
            }
            // As GStreamer lays a picture out without: rows rounded up to
            // four bytes, the chroma after an even number of luma rows.
            None if planes == 2 => {
                let stride = width.next_multiple_of(4);
                ([0, stride * height.next_multiple_of(2)], [stride, stride])
            }
            None => ([0, 0], [width * 4, 0]),
        };
        let mut map = MapInfo {
            memory: ptr::null_mut(),
            flags: 0,
            data: ptr::null_mut(),
            size: 0,
            maxsize: 0,
            user_data: [ptr::null_mut(); 4],
            reserved: [ptr::null_mut(); 4],
        };
        if (gst.buffer_map)(buffer, &mut map, MAP_READ) == 0 {
            return;
        }
        if !map.data.is_null() {
            let bytes = std::slice::from_raw_parts(map.data, map.size);
            let pixels = match shape.nv12 {
                Some((matrix, full_range)) => {
                    let chroma = width.next_multiple_of(2);
                    tap::rows(bytes, offsets[0], strides[0], height, width)
                        .zip(tap::rows(
                            bytes,
                            offsets[1],
                            strides[1],
                            height.div_ceil(2),
                            chroma,
                        ))
                        .map(|(y, uv)| TapPixels::Nv12 {
                            y,
                            y_stride: strides[0],
                            uv,
                            uv_stride: strides[1],
                            matrix,
                            full_range,
                        })
                }
                None => tap::rows(bytes, offsets[0], strides[0], height, width * 4).map(|data| {
                    TapPixels::Bgra {
                        data,
                        stride: strides[0],
                    }
                }),
            };
            if let Some(pixels) = pixels {
                tap::hand(&TapFrame {
                    width: shape.width,
                    height: shape.height,
                    pixels,
                    time,
                    facing: Some(facing),
                });
            }
        }
        (gst.buffer_unmap)(buffer, &mut map);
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
    fn colorimetry_names_the_matrix_and_range() {
        assert_eq!(colors(Some(b"bt709"), 480), (YuvMatrix::Bt709, false));
        assert_eq!(colors(Some(b"jpeg"), 1080), (YuvMatrix::Bt601, true));
        assert_eq!(colors(Some(b"1:4:0:0"), 1080), (YuvMatrix::Bt601, true));
        assert_eq!(colors(Some(b"2:3:5:1"), 480), (YuvMatrix::Bt709, false));
        assert_eq!(colors(None, 720), (YuvMatrix::Bt709, false));
        assert_eq!(colors(None, 480), (YuvMatrix::Bt601, false));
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
