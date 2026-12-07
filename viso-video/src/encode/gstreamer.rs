//! Linux: a GStreamer pipeline, loaded at run time, from an `appsrc` the
//! pictures are pushed into through the first encoder installed that opens
//! — VA-API, NVENC or V4L2 in hardware, else x264, x265 or OpenH264 — to an
//! `appsink` the packets are pulled from, as an Annex B byte stream whose
//! keyframes the parser leads with the parameter sets. The encoder's
//! bitrate is set on the running element, in the unit it counts in.
//!
//! The libraries are opened on first use, so a program runs where GStreamer
//! is not installed and only its encoders fail, as `Unsupported`.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use viso_media::Transfer;

use super::nal::{self, ParameterSets};
use super::{EncoderConfig, H264Profile, Packet, Picture};
use crate::{Codec, VideoError};

type GstElement = c_void;
type GstBuffer = c_void;
type GstSample = c_void;
type GstEvent = c_void;
type GstBus = c_void;

/// The head of `GstMiniObject`, the same in every 1.x release.
#[repr(C)]
struct MiniObject {
    kind: usize,
    refcount: c_int,
    lockstate: c_int,
    flags: c_uint,
    copy: *mut c_void,
    dispose: *mut c_void,
    free: *mut c_void,
    priv_uint: c_uint,
    priv_pointer: *mut c_void,
}

/// `GstBuffer`.
#[repr(C)]
struct Buffer {
    mini_object: MiniObject,
    pool: *mut c_void,
    pts: u64,
    dts: u64,
    duration: u64,
    offset: u64,
    offset_end: u64,
}

/// The head of `GstMessage`.
#[repr(C)]
struct Message {
    mini_object: MiniObject,
    kind: c_uint,
}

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

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *const c_char,
}

const STATE_NULL: c_uint = 1;
const STATE_PAUSED: c_uint = 3;
const STATE_PLAYING: c_uint = 4;
const STATE_CHANGE_FAILURE: c_int = 0;
const MAP_READ: c_uint = 1;
const MAP_WRITE: c_uint = 2;
const MESSAGE_EOS: c_uint = 1;
const MESSAGE_ERROR: c_uint = 1 << 1;
const CLOCK_TIME_NONE: u64 = u64::MAX;
const FORMAT_TIME: c_int = 3;

/// The entry points used, out of libraries opened once for the process and
/// never closed.
struct Gst {
    parse_launch: unsafe extern "C" fn(*const c_char, *mut *mut GError) -> *mut GstElement,
    element_factory_find: unsafe extern "C" fn(*const c_char) -> *mut c_void,
    element_set_state: unsafe extern "C" fn(*mut GstElement, c_uint) -> c_int,
    element_get_state:
        unsafe extern "C" fn(*mut GstElement, *mut c_uint, *mut c_uint, u64) -> c_int,
    element_send_event: unsafe extern "C" fn(*mut GstElement, *mut GstEvent) -> c_int,
    element_get_bus: unsafe extern "C" fn(*mut GstElement) -> *mut GstBus,
    bin_get_by_name: unsafe extern "C" fn(*mut GstElement, *const c_char) -> *mut GstElement,
    bus_pop_filtered: unsafe extern "C" fn(*mut GstBus, c_uint) -> *mut Message,
    message_parse_error: unsafe extern "C" fn(*mut Message, *mut *mut GError, *mut *mut c_char),
    object_unref: unsafe extern "C" fn(*mut c_void),
    mini_object_unref: unsafe extern "C" fn(*mut c_void),
    buffer_new_allocate: unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> *mut GstBuffer,
    buffer_map: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo, c_uint) -> c_int,
    buffer_unmap: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo),
    sample_get_buffer: unsafe extern "C" fn(*mut GstSample) -> *mut GstBuffer,
    sample_get_segment: unsafe extern "C" fn(*mut GstSample) -> *mut c_void,
    segment_to_running_time: unsafe extern "C" fn(*const c_void, c_int, u64) -> u64,
    app_src_push_buffer: unsafe extern "C" fn(*mut GstElement, *mut GstBuffer) -> c_int,
    app_src_end_of_stream: unsafe extern "C" fn(*mut GstElement) -> c_int,
    app_sink_try_pull_sample: unsafe extern "C" fn(*mut GstElement, u64) -> *mut GstSample,
    app_sink_is_eos: unsafe extern "C" fn(*mut GstElement) -> c_int,
    force_key_unit: unsafe extern "C" fn(u64, c_int, c_uint) -> *mut GstEvent,
    structure_from_string: unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> *mut c_void,
    structure_free: unsafe extern "C" fn(*mut c_void),
    object_set: unsafe extern "C" fn(*mut c_void, *const c_char, ...),
    error_free: unsafe extern "C" fn(*mut GError),
    free: unsafe extern "C" fn(*mut c_void),
}

// SAFETY: the table holds plain function pointers into libraries that stay
// loaded for the life of the process; GStreamer's calls are thread-safe.
unsafe impl Send for Gst {}
// SAFETY: as above; the table is never written after it is filled.
unsafe impl Sync for Gst {}

/// An opened library's handle, never closed.
struct Library(*mut c_void);

impl Library {
    fn open(name: &CStr) -> Option<Library> {
        // SAFETY: `name` is a NUL-terminated library name; the handle is
        // kept for the life of the process.
        let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        (!handle.is_null()).then_some(Library(handle))
    }

    /// The entry point `name`, as the function pointer type `F`.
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

fn gst() -> Option<&'static Gst> {
    static GST: OnceLock<Option<Gst>> = OnceLock::new();
    GST.get_or_init(Gst::load).as_ref()
}

impl Gst {
    fn load() -> Option<Gst> {
        let gst = Library::open(c"libgstreamer-1.0.so.0")?;
        let app = Library::open(c"libgstapp-1.0.so.0")?;
        let video = Library::open(c"libgstvideo-1.0.so.0")?;
        let gobject = Library::open(c"libgobject-2.0.so.0")?;
        let glib = Library::open(c"libglib-2.0.so.0")?;
        // SAFETY: each symbol is given its C signature from the GStreamer,
        // GObject and GLib headers; `gst_init_check` takes no arguments
        // here.
        unsafe {
            let init: unsafe extern "C" fn(*mut c_int, *mut c_void, *mut *mut GError) -> c_int =
                gst.get(c"gst_init_check")?;
            if init(ptr::null_mut(), ptr::null_mut(), ptr::null_mut()) == 0 {
                return None;
            }
            Some(Gst {
                parse_launch: gst.get(c"gst_parse_launch")?,
                element_factory_find: gst.get(c"gst_element_factory_find")?,
                element_set_state: gst.get(c"gst_element_set_state")?,
                element_get_state: gst.get(c"gst_element_get_state")?,
                element_send_event: gst.get(c"gst_element_send_event")?,
                element_get_bus: gst.get(c"gst_element_get_bus")?,
                bin_get_by_name: gst.get(c"gst_bin_get_by_name")?,
                bus_pop_filtered: gst.get(c"gst_bus_pop_filtered")?,
                message_parse_error: gst.get(c"gst_message_parse_error")?,
                object_unref: gst.get(c"gst_object_unref")?,
                mini_object_unref: gst.get(c"gst_mini_object_unref")?,
                buffer_new_allocate: gst.get(c"gst_buffer_new_allocate")?,
                buffer_map: gst.get(c"gst_buffer_map")?,
                buffer_unmap: gst.get(c"gst_buffer_unmap")?,
                sample_get_buffer: gst.get(c"gst_sample_get_buffer")?,
                sample_get_segment: gst.get(c"gst_sample_get_segment")?,
                segment_to_running_time: gst.get(c"gst_segment_to_running_time")?,
                app_src_push_buffer: app.get(c"gst_app_src_push_buffer")?,
                app_src_end_of_stream: app.get(c"gst_app_src_end_of_stream")?,
                app_sink_try_pull_sample: app.get(c"gst_app_sink_try_pull_sample")?,
                app_sink_is_eos: app.get(c"gst_app_sink_is_eos")?,
                force_key_unit: video.get(c"gst_video_event_new_upstream_force_key_unit")?,
                structure_from_string: gst.get(c"gst_structure_from_string")?,
                structure_free: gst.get(c"gst_structure_free")?,
                object_set: gobject.get(c"g_object_set")?,
                error_free: glib.get(c"g_error_free")?,
                free: glib.get(c"g_free")?,
            })
        }
    }

    fn has(&self, factory: &str) -> bool {
        let Ok(name) = CString::new(factory) else {
            return false;
        };
        // SAFETY: a lookup by a NUL-terminated name; the factory found is
        // let go at once.
        unsafe {
            let f = (self.element_factory_find)(name.as_ptr());
            if f.is_null() {
                return false;
            }
            (self.object_unref)(f);
            true
        }
    }

    /// The error `error` holds, freed.
    ///
    /// # Safety
    ///
    /// `error` is null or an error GStreamer handed over.
    unsafe fn take_error(&self, error: *mut GError) -> String {
        if error.is_null() {
            return "unknown error".into();
        }
        // SAFETY: a live GError, its message a C string, freed once.
        unsafe {
            let text = CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned();
            (self.error_free)(error);
            text
        }
    }
}

/// `factory`'s `bitrate` property for `bps` bits a second: kbit/s for
/// most, bit/s for OpenH264's; x265's tops out at 100 Mbit/s.
fn bitrate_property(factory: &str, bps: u32) -> u32 {
    match factory {
        "openh264enc" => bps,
        "x265enc" => (bps / 1000).clamp(1, 102_400),
        _ => (bps / 1000).max(1),
    }
}

/// The encoders tried, best first: each factory, and its element as a
/// launch line for `config`.
fn candidates(config: &EncoderConfig) -> Vec<(&'static str, String)> {
    let kbps = (config.bitrate / 1000).max(1);
    let bps = config.bitrate;
    let x265_kbps = bitrate_property("x265enc", bps);
    let gop = config.keyframe_interval;
    let rt = config.realtime;
    let preset = if rt { "ultrafast" } else { "medium" };
    let tune = if rt { " tune=zerolatency" } else { "" };
    // x265's fastest preset skips the analysis of a block whose
    // neighbours it skipped (`rskip`), and so keeps a block that changed
    // as it was: a picture's flat patches flipping stay unflipped.
    let x265_extra = if rt { ":rskip=0" } else { "" };
    match config.codec {
        Codec::Hevc => vec![
            (
                "vah265enc",
                format!("vah265enc bitrate={kbps} key-int-max={gop} b-frames=0"),
            ),
            (
                "vaapih265enc",
                format!("vaapih265enc bitrate={kbps} keyframe-period={gop} max-bframes=0"),
            ),
            (
                "nvh265enc",
                format!("nvh265enc bitrate={kbps} gop-size={gop} zerolatency={rt}"),
            ),
            (
                "v4l2h265enc",
                format!(
                    "v4l2h265enc extra-controls=\"controls,video_bitrate={bps},video_gop_size={gop}\""
                ),
            ),
            (
                "x265enc",
                format!(
                    "x265enc bitrate={x265_kbps} key-int-max={gop} speed-preset={preset}{tune} option-string=\"bframes=0{x265_extra}\""
                ),
            ),
        ],
        _ => vec![
            (
                "vah264enc",
                format!("vah264enc bitrate={kbps} key-int-max={gop} b-frames=0"),
            ),
            (
                "vaapih264enc",
                format!("vaapih264enc bitrate={kbps} keyframe-period={gop} max-bframes=0"),
            ),
            (
                "nvh264enc",
                format!("nvh264enc bitrate={kbps} gop-size={gop} zerolatency={rt}"),
            ),
            (
                "v4l2h264enc",
                format!(
                    "v4l2h264enc extra-controls=\"controls,video_bitrate={bps},h264_i_frame_period={gop}\""
                ),
            ),
            (
                "x264enc",
                format!(
                    "x264enc bitrate={kbps} key-int-max={gop} bframes=0 speed-preset={preset}{tune}"
                ),
            ),
            (
                "openh264enc",
                format!("openh264enc bitrate={bps} gop-size={gop}"),
            ),
        ],
    }
}

/// How a picture of one layout lies in a GStreamer buffer.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Layout {
    Nv12,
    P010,
    Bgrx,
}

impl Layout {
    fn of(picture: &Picture<'_>) -> Layout {
        match picture {
            Picture::Nv12(p) if p.wide => Layout::P010,
            Picture::Nv12(_) => Layout::Nv12,
            Picture::Bgra { .. } => Layout::Bgrx,
        }
    }

    fn caps(self) -> &'static str {
        match self {
            Layout::Nv12 => "NV12",
            Layout::P010 => "P010_10LE",
            Layout::Bgrx => "BGRx",
        }
    }

    /// GStreamer's default stride for a row of `width` (four-byte aligned).
    fn stride(self, width: usize) -> usize {
        let bytes = match self {
            Layout::Nv12 => width,
            Layout::P010 => width * 2,
            Layout::Bgrx => width * 4,
        };
        bytes.next_multiple_of(4)
    }

    fn size(self, width: usize, height: usize) -> usize {
        let s = self.stride(width);
        match self {
            Layout::Bgrx => s * height,
            _ => s * height + s * height.div_ceil(2),
        }
    }
}

/// A running pipeline.
struct Pipeline {
    pipeline: *mut GstElement,
    src: *mut GstElement,
    /// The encoder, and the factory it was made by.
    enc: *mut GstElement,
    factory: &'static str,
    sink: *mut GstElement,
    bus: *mut GstBus,
    layout: Layout,
}

pub struct Encoder {
    gst: &'static Gst,
    config: EncoderConfig,
    pipe: Option<Pipeline>,
    /// The encoder that opened, tried first the next time.
    chosen: Option<usize>,
    sets: Option<ParameterSets>,
    /// Packets of a stream ended by `flush`, not yet taken.
    flushed: VecDeque<Packet>,
}

// SAFETY: GStreamer's objects are thread-safe and reference counted; the
// pipeline is driven one call at a time, as `&mut self` ensures.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(config: &EncoderConfig) -> Result<Encoder, VideoError> {
        let gst = gst().ok_or(VideoError::Unsupported)?;
        if !candidates(config).iter().any(|(f, _)| gst.has(f)) {
            return Err(VideoError::Unsupported);
        }
        Ok(Encoder {
            gst,
            config: *config,
            pipe: None,
            chosen: None,
            sets: None,
            flushed: VecDeque::new(),
        })
    }

    /// Opens the pipeline for pictures of `layout`, through the first
    /// encoder that starts.
    fn open(&mut self, layout: Layout) -> Result<(), VideoError> {
        let c = &self.config;
        let (num, den) = ((c.frame_rate * 1000.0).round() as u64, 1000);
        let colorimetry = match c.transfer {
            Transfer::Sdr => "bt709",
            Transfer::Pq => "bt2100-pq",
            Transfer::Hlg => "bt2100-hlg",
        };
        let (parse, caps) = match (c.codec, c.depth()) {
            (Codec::Hevc, 10) => (
                "h265parse",
                "video/x-h265,stream-format=byte-stream,alignment=au,profile=main-10",
            ),
            (Codec::Hevc, _) => (
                "h265parse",
                "video/x-h265,stream-format=byte-stream,alignment=au",
            ),
            _ => (
                "h264parse",
                "video/x-h264,stream-format=byte-stream,alignment=au",
            ),
        };
        // The H.264 profile, asked of the encoder by the caps it feeds: the
        // one named, else one inside it, best first (an encoder naming
        // only Baseline codes it constrained; a 4:2:0 8-bit one, whatever
        // the pictures came as).
        let profile = match (c.codec, c.profile) {
            (Codec::Hevc, _) => "",
            (_, H264Profile::ConstrainedBaseline) => {
                " ! video/x-h264,profile={ constrained-baseline, baseline }"
            }
            (_, H264Profile::Main) => {
                " ! video/x-h264,profile={ main, constrained-baseline, baseline }"
            }
            (_, H264Profile::High) => {
                " ! video/x-h264,profile={ high, main, constrained-baseline, baseline }"
            }
        };
        let frame = layout.size(c.width as usize, c.height as usize);
        let mut list = candidates(c);
        if let Some(i) = self.chosen {
            let first = list.remove(i);
            list.insert(0, first);
        }
        let mut last = String::from("no encoder installed");
        for (factory, element) in list {
            if !self.gst.has(factory) {
                continue;
            }
            // Ten bits in the format each encoder takes them in, so the
            // converter does not hand over eight.
            let raw = match (c.depth(), factory) {
                (10, "x265enc") => " ! video/x-raw,format=I420_10LE",
                (10, _) => " ! video/x-raw,format=P010_10LE",
                _ => "",
            };
            let line = format!(
                "appsrc name=src format=time block=true max-bytes={} \
                 caps=video/x-raw,format={},width={},height={},framerate={num}/{den},colorimetry={colorimetry} \
                 ! videoconvert{raw} ! {element} name=enc{profile} ! {parse} config-interval=-1 ! {caps} \
                 ! appsink name=sink sync=false",
                frame * 4,
                layout.caps(),
                c.width,
                c.height,
            );
            match self.launch(&line, layout, factory) {
                Ok(p) => {
                    self.chosen = candidates(c).iter().position(|(f, _)| *f == factory);
                    self.pipe = Some(p);
                    return Ok(());
                }
                Err(e) => last = format!("{factory}: {e}"),
            }
        }
        Err(VideoError::Encode(last))
    }

    fn launch(
        &self,
        line: &str,
        layout: Layout,
        factory: &'static str,
    ) -> Result<Pipeline, String> {
        let g = self.gst;
        let line = CString::new(line).map_err(|e| e.to_string())?;
        // SAFETY: GStreamer calls on objects this function made or was
        // handed; each reference taken is kept in the pipeline returned or
        // let go on the way out.
        unsafe {
            let mut error = ptr::null_mut();
            let pipeline = (g.parse_launch)(line.as_ptr(), &mut error);
            if !error.is_null() || pipeline.is_null() {
                let e = g.take_error(error);
                if !pipeline.is_null() {
                    (g.object_unref)(pipeline);
                }
                return Err(e);
            }
            let src = (g.bin_get_by_name)(pipeline, c"src".as_ptr());
            let enc = (g.bin_get_by_name)(pipeline, c"enc".as_ptr());
            let sink = (g.bin_get_by_name)(pipeline, c"sink".as_ptr());
            let bus = (g.element_get_bus)(pipeline);
            let pipe = Pipeline {
                pipeline,
                src,
                enc,
                factory,
                sink,
                bus,
                layout,
            };
            if src.is_null() || enc.is_null() || sink.is_null() || bus.is_null() {
                self.close(pipe);
                return Err("the pipeline lost its ends".into());
            }
            // An encoder whose device does not open fails here.
            let mut s = (g.element_set_state)(pipeline, STATE_PAUSED);
            if s != STATE_CHANGE_FAILURE {
                s = (g.element_set_state)(pipeline, STATE_PLAYING);
            }
            if s == STATE_CHANGE_FAILURE {
                let e = self
                    .bus_error(&pipe)
                    .unwrap_or_else(|| "it did not start".into());
                self.close(pipe);
                return Err(e);
            }
            Ok(pipe)
        }
    }

    /// The first error the pipeline's bus holds; `Some("")` at its end.
    fn bus_error(&self, pipe: &Pipeline) -> Option<String> {
        let g = self.gst;
        // SAFETY: the pipeline's bus; a message popped is read and let go.
        unsafe {
            let m = (g.bus_pop_filtered)(pipe.bus, MESSAGE_ERROR);
            if m.is_null() {
                return None;
            }
            let mut error = ptr::null_mut();
            let mut debug = ptr::null_mut();
            (g.message_parse_error)(m, &mut error, &mut debug);
            if !debug.is_null() {
                (g.free)(debug.cast());
            }
            (g.mini_object_unref)(m.cast());
            Some(g.take_error(error))
        }
    }

    fn close(&self, pipe: Pipeline) {
        let g = self.gst;
        // SAFETY: the references the pipeline holds, each let go once,
        // after the pipeline is stopped.
        unsafe {
            (g.element_set_state)(pipe.pipeline, STATE_NULL);
            let mut state = 0;
            (g.element_get_state)(pipe.pipeline, &mut state, ptr::null_mut(), CLOCK_TIME_NONE);
            for o in [pipe.src, pipe.enc, pipe.sink, pipe.bus] {
                if !o.is_null() {
                    (g.object_unref)(o);
                }
            }
            (g.object_unref)(pipe.pipeline);
        }
    }

    /// Sets the running encoder's bitrate; a stream begun later opens at
    /// it.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), VideoError> {
        self.config.bitrate = bits_per_second;
        let Some(pipe) = &self.pipe else {
            return Ok(());
        };
        let g = self.gst;
        if pipe.factory.starts_with("v4l2") {
            // V4L2 encoders take their controls as a structure, applied to
            // the open device when set.
            let controls =
                CString::new(format!("controls,video_bitrate={bits_per_second}")).expect("no NUL");
            // SAFETY: a structure parsed from a NUL-terminated string, set
            // on the encoder (which copies it) and freed.
            unsafe {
                let s = (g.structure_from_string)(controls.as_ptr(), ptr::null_mut());
                if s.is_null() {
                    return Err(VideoError::Encode("the controls do not parse".into()));
                }
                (g.object_set)(
                    pipe.enc,
                    c"extra-controls".as_ptr(),
                    s,
                    ptr::null::<c_char>(),
                );
                (g.structure_free)(s);
            }
        } else {
            let value: c_uint = bitrate_property(pipe.factory, bits_per_second);
            // SAFETY: the encoder's `bitrate`, a `guint` property on every
            // element tried but V4L2's, set from a matching vararg.
            unsafe {
                (g.object_set)(pipe.enc, c"bitrate".as_ptr(), value, ptr::null::<c_char>());
            }
        }
        Ok(())
    }

    /// Keeps the rate for the pictures' durations and a stream begun
    /// later: the running pipeline's caps hold the rate it opened at.
    pub fn set_frame_rate(&mut self, frame_rate: f64) -> Result<(), VideoError> {
        self.config.frame_rate = frame_rate;
        Ok(())
    }

    pub fn push(
        &mut self,
        picture: Picture<'_>,
        pts: Duration,
        key: bool,
    ) -> Result<(), VideoError> {
        let layout = Layout::of(&picture);
        match &self.pipe {
            None => self.open(layout)?,
            Some(p) if p.layout != layout => {
                return Err(VideoError::Encode(
                    "a picture of another layout than the first".into(),
                ));
            }
            Some(_) => {}
        }
        let g = self.gst;
        let pipe = self.pipe.as_ref().expect("opened");
        if let Some(e) = self.bus_error(pipe) {
            return Err(VideoError::Encode(e));
        }
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        let stride = layout.stride(w);
        let ns = pts.as_nanos() as u64;
        // SAFETY: a buffer of the layout's size, mapped for writing while
        // the rows are copied in, each within its plane; its times are set
        // through its public fields before it is handed to `appsrc`, which
        // takes it.
        unsafe {
            if key {
                (g.element_send_event)(pipe.sink, (g.force_key_unit)(ns, 1, 0));
            }
            let buffer =
                (g.buffer_new_allocate)(ptr::null_mut(), layout.size(w, h), ptr::null_mut());
            if buffer.is_null() {
                return Err(VideoError::Encode("no buffer".into()));
            }
            let mut map: MapInfo = std::mem::zeroed();
            if (g.buffer_map)(buffer, &mut map, MAP_WRITE) == 0 {
                (g.mini_object_unref)(buffer);
                return Err(VideoError::Encode("the buffer does not map".into()));
            }
            let copy = |at: usize, src: &[u8], src_stride: usize, rows: usize, row: usize| {
                for r in 0..rows {
                    ptr::copy_nonoverlapping(
                        src.as_ptr().add(r * src_stride),
                        map.data.add(at + r * stride),
                        row,
                    );
                }
            };
            match picture {
                Picture::Nv12(p) => {
                    let row = w * if p.wide { 2 } else { 1 };
                    copy(0, p.y, p.y_stride, h, row);
                    copy(stride * h, p.uv, p.uv_stride, h / 2, row);
                }
                Picture::Bgra { data, stride: s } => copy(0, data, s, h, w * 4),
            }
            (g.buffer_unmap)(buffer, &mut map);
            let b = buffer.cast::<Buffer>();
            (*b).pts = ns;
            (*b).dts = CLOCK_TIME_NONE;
            (*b).duration = (1e9 / self.config.frame_rate) as u64;
            let flow = (g.app_src_push_buffer)(pipe.src, buffer);
            if flow != 0 {
                let e = self
                    .bus_error(pipe)
                    .unwrap_or_else(|| format!("flow {flow}"));
                return Err(VideoError::Encode(e));
            }
        }
        Ok(())
    }

    /// The next packet the sink holds, waiting up to `wait` nanoseconds.
    fn pull(&mut self, wait: u64) -> Result<Option<Packet>, VideoError> {
        let Some(pipe) = &self.pipe else {
            return Ok(None);
        };
        if let Some(e) = self.bus_error(pipe) {
            return Err(VideoError::Encode(e));
        }
        let g = self.gst;
        let codec = self.config.codec;
        // SAFETY: a sample pulled from the sink, its buffer mapped for
        // reading while it is copied out, then let go.
        let (bytes, pts) = unsafe {
            let sample = (g.app_sink_try_pull_sample)(pipe.sink, wait);
            if sample.is_null() {
                return Ok(None);
            }
            let buffer = (g.sample_get_buffer)(sample);
            let mut map: MapInfo = std::mem::zeroed();
            if buffer.is_null() || (g.buffer_map)(buffer, &mut map, MAP_READ) == 0 {
                (g.mini_object_unref)(sample);
                return Err(VideoError::Encode("a packet that does not map".into()));
            }
            // Encoders shift their times (by a thousand hours, so none goes
            // negative); the segment maps them back to the stream's own,
            // which are the pictures' as pushed.
            let pts = (*buffer.cast::<Buffer>()).pts;
            let segment = (g.sample_get_segment)(sample);
            let pts = if segment.is_null() || pts == CLOCK_TIME_NONE {
                pts
            } else {
                (g.segment_to_running_time)(segment, FORMAT_TIME, pts)
            };
            let bytes = std::slice::from_raw_parts(map.data, map.size).to_vec();
            (g.buffer_unmap)(buffer, &mut map);
            (g.mini_object_unref)(sample);
            (bytes, pts)
        };
        let units = nal::split_annex_b(&bytes);
        if let Some(sets) = nal::parameter_sets(codec, units.iter().copied()) {
            self.sets.get_or_insert(sets);
        }
        let keyframe = units.iter().any(|u| nal::is_key(codec, u));
        let data = nal::length_prefixed(
            units
                .iter()
                .copied()
                .filter(|u| !nal::is_parameter_set(codec, u)),
        );
        Ok(Some(Packet {
            data,
            pts: if pts == CLOCK_TIME_NONE {
                Duration::ZERO
            } else {
                Duration::from_nanos(pts)
            },
            keyframe,
        }))
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        match self.flushed.pop_front() {
            Some(p) => Ok(Some(p)),
            None => self.pull(0),
        }
    }

    pub fn wait_packet(&mut self, timeout: Duration) -> Result<Option<Packet>, VideoError> {
        match self.flushed.pop_front() {
            Some(p) => Ok(Some(p)),
            None => self.pull(timeout.as_nanos() as u64),
        }
    }

    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        self.sets.clone()
    }

    /// Ends the stream so the encoder gives up every picture; the packets
    /// are kept for `next_packet`, and the next picture opens a new stream.
    pub fn flush(&mut self) -> Result<(), VideoError> {
        let Some(pipe) = &self.pipe else {
            return Ok(());
        };
        let g = self.gst;
        // SAFETY: the open pipeline's source.
        unsafe { (g.app_src_end_of_stream)(pipe.src) };
        let mut held = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        let result = loop {
            match self.pull(50_000_000) {
                Ok(Some(p)) => held.push(p),
                Ok(None) => {
                    let pipe = self.pipe.as_ref().expect("open");
                    // SAFETY: the open pipeline's sink and bus.
                    let ended = unsafe {
                        (g.app_sink_is_eos)(pipe.sink) != 0 || {
                            let m = (g.bus_pop_filtered)(pipe.bus, MESSAGE_EOS);
                            let some = !m.is_null();
                            if some {
                                (g.mini_object_unref)(m.cast());
                            }
                            some
                        }
                    };
                    if ended {
                        break Ok(());
                    }
                    if Instant::now() > deadline {
                        break Err(VideoError::Encode("the encoder did not finish".into()));
                    }
                }
                Err(e) => break Err(e),
            }
        };
        let pipe = self.pipe.take().expect("open");
        self.close(pipe);
        self.flushed.extend(held);
        result
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if let Some(pipe) = self.pipe.take() {
            self.close(pipe);
        }
    }
}
