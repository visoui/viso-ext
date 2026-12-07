//! Linux: a GStreamer pipeline, loaded at run time —
//! `filesrc ! decodebin ! videoconvert ! appsink` — its sink taking NV12, or
//! P010 for a 10-bit stream (the converter keeps a decoder's depth and
//! passes its planes through untouched where it already writes them so).
//! `decodebin` picks the demuxer and decoder, hardware where the system
//! ranks one first (VA-API, V4L2). The sink does not wait on a clock, so
//! the pipeline decodes as fast as pictures are pulled, a few ahead.
//!
//! A picture is handed out mapped where GStreamer wrote it, laid out as its
//! video metadata says, until the next is pulled. A seek is a flushing seek
//! to the sync frame before the time (a frame early, so the frame on screen
//! at it comes), every frame from there decoded; the caller drops what
//! comes before the frame it wants.
//!
//! The libraries are opened on first use, so a program runs where GStreamer
//! is not installed and only opening a video fails, as `Unsupported`.

use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;
use std::time::Duration;

use crate::encode::{nal, obu};
use crate::{Codec, Engine, Nv12, ParameterSets, Transfer, VideoError, VideoInfo, YuvMatrix};

type GstElement = c_void;
type GstBus = c_void;
type GstSample = c_void;
type GstBuffer = c_void;
type GstCaps = c_void;
type GstStructure = c_void;
type GstPad = c_void;
type GstIterator = c_void;
type GstSegment = c_void;
type GstElementFactory = c_void;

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

/// The head of `GstMessage`.
#[repr(C)]
struct Message {
    mini_object: MiniObject,
    kind: c_uint,
}

/// The head of `GstBuffer`.
#[repr(C)]
struct Buffer {
    mini_object: MiniObject,
    pool: *mut c_void,
    pts: u64,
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

/// `GValue`: a type and two words of data, zeroed when unset.
#[repr(C)]
struct GValue {
    kind: usize,
    data: [u64; 2],
}

/// A node of a `GList`.
#[repr(C)]
struct GList {
    data: *mut c_void,
    next: *mut GList,
    prev: *mut GList,
}

const STATE_NULL: c_uint = 1;
const STATE_PAUSED: c_uint = 3;
const STATE_PLAYING: c_uint = 4;
const STATE_CHANGE_FAILURE: c_int = 0;

const FORMAT_TIME: c_int = 3;
const SEEK_FLAG_FLUSH: c_uint = 1 << 0;
const SEEK_FLAG_KEY_UNIT: c_uint = 1 << 2;
const SEEK_FLAG_SNAP_BEFORE: c_uint = 1 << 5;

const MESSAGE_ERROR: c_uint = 1 << 1;

const MAP_READ: c_uint = 1 << 0;
const MAP_WRITE: c_uint = 1 << 1;

const ITERATOR_OK: c_int = 1;
const ITERATOR_RESYNC: c_int = 2;

const CLOCK_TIME_NONE: u64 = u64::MAX;

/// `GstElementFactoryListType`'s kinds of element, read off their class.
const FACTORY_DECODER: u64 = 1 << 0;
const FACTORY_DEMUXER: u64 = 1 << 5;
const FACTORY_PARSER: u64 = 1 << 6;
const FACTORY_DEPAYLOADER: u64 = 1 << 8;
const FACTORY_DECRYPTOR: u64 = 1 << 10;
const FACTORY_HARDWARE: u64 = 1 << 12;
/// The elements `decodebin` plugs from.
const FACTORY_DECODABLE: u64 =
    FACTORY_DECODER | FACTORY_DEMUXER | FACTORY_PARSER | FACTORY_DEPAYLOADER | FACTORY_DECRYPTOR;
/// `GST_RANK_MARGINAL`, the lowest rank `decodebin` plugs.
const RANK_MARGINAL: c_uint = 64;
const PAD_SINK: c_int = 2;

/// How long a pull waits for a picture before the pipeline is taken to
/// have stalled, in nanoseconds.
const PULL_WAIT: u64 = 20_000_000_000;

/// The entry points used, out of the libraries opened once for the process
/// and never closed.
struct Gst {
    parse_launch: unsafe extern "C" fn(*const c_char, *mut *mut GError) -> *mut GstElement,
    bin_get_by_name: unsafe extern "C" fn(*mut GstElement, *const c_char) -> *mut GstElement,
    bin_iterate_recurse: unsafe extern "C" fn(*mut GstElement) -> *mut GstIterator,
    iterator_next: unsafe extern "C" fn(*mut GstIterator, *mut GValue) -> c_int,
    iterator_resync: unsafe extern "C" fn(*mut GstIterator),
    iterator_free: unsafe extern "C" fn(*mut GstIterator),
    element_set_state: unsafe extern "C" fn(*mut GstElement, c_uint) -> c_int,
    element_get_state:
        unsafe extern "C" fn(*mut GstElement, *mut c_uint, *mut c_uint, u64) -> c_int,
    element_seek_simple: unsafe extern "C" fn(*mut GstElement, c_int, c_uint, i64) -> c_int,
    element_query_duration: unsafe extern "C" fn(*mut GstElement, c_int, *mut i64) -> c_int,
    element_get_bus: unsafe extern "C" fn(*mut GstElement) -> *mut GstBus,
    element_get_static_pad: unsafe extern "C" fn(*mut GstElement, *const c_char) -> *mut GstPad,
    pad_get_current_caps: unsafe extern "C" fn(*mut GstPad) -> *mut GstCaps,
    bus_pop: unsafe extern "C" fn(*mut GstBus) -> *mut Message,
    message_parse_error: unsafe extern "C" fn(*mut Message, *mut *mut GError, *mut *mut c_char),
    mini_object_unref: unsafe extern "C" fn(*mut c_void),
    object_unref: unsafe extern "C" fn(*mut c_void),
    object_get_name: unsafe extern "C" fn(*mut c_void) -> *mut c_char,
    element_get_factory: unsafe extern "C" fn(*mut GstElement) -> *mut c_void,
    sample_get_buffer: unsafe extern "C" fn(*mut GstSample) -> *mut GstBuffer,
    sample_get_caps: unsafe extern "C" fn(*mut GstSample) -> *mut GstCaps,
    sample_get_segment: unsafe extern "C" fn(*mut GstSample) -> *mut GstSegment,
    segment_to_stream_time: unsafe extern "C" fn(*mut GstSegment, c_int, u64) -> u64,
    buffer_map: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo, c_uint) -> c_int,
    buffer_unmap: unsafe extern "C" fn(*mut GstBuffer, *mut MapInfo),
    caps_get_structure: unsafe extern "C" fn(*mut GstCaps, c_uint) -> *mut GstStructure,
    structure_get_name: unsafe extern "C" fn(*mut GstStructure) -> *const c_char,
    structure_get_int: unsafe extern "C" fn(*mut GstStructure, *const c_char, *mut c_int) -> c_int,
    structure_get_fraction:
        unsafe extern "C" fn(*mut GstStructure, *const c_char, *mut c_int, *mut c_int) -> c_int,
    structure_get_string: unsafe extern "C" fn(*mut GstStructure, *const c_char) -> *const c_char,
    app_sink_try_pull_sample: unsafe extern "C" fn(*mut GstElement, u64) -> *mut GstSample,
    app_sink_try_pull_preroll: unsafe extern "C" fn(*mut GstElement, u64) -> *mut GstSample,
    app_sink_is_eos: unsafe extern "C" fn(*mut GstElement) -> c_int,
    app_src_push_buffer: unsafe extern "C" fn(*mut GstElement, *mut GstBuffer) -> c_int,
    buffer_new_allocate: unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> *mut GstBuffer,
    value_get_object: unsafe extern "C" fn(*const GValue) -> *mut c_void,
    object_set: unsafe extern "C" fn(*mut c_void, *const c_char, ...),
    signal_connect_data: unsafe extern "C" fn(
        *mut c_void,
        *const c_char,
        *const c_void,
        *mut c_void,
        *const c_void,
        c_int,
    ) -> u64,
    value_unset: unsafe extern "C" fn(*mut GValue),
    error_free: unsafe extern "C" fn(*mut GError),
    free: unsafe extern "C" fn(*mut c_void),
    /// `gst_buffer_get_video_meta`, where `libgstvideo` is installed.
    buffer_get_video_meta: Option<unsafe extern "C" fn(*mut GstBuffer) -> *mut VideoMeta>,
    element_factory_find: unsafe extern "C" fn(*const c_char) -> *mut GstElementFactory,
    element_factory_list_get_elements: unsafe extern "C" fn(u64, c_uint) -> *mut GList,
    element_factory_list_filter:
        unsafe extern "C" fn(*mut GList, *const GstCaps, c_int, c_int) -> *mut GList,
    element_factory_list_is_type: unsafe extern "C" fn(*mut GstElementFactory, u64) -> c_int,
    plugin_feature_get_rank: unsafe extern "C" fn(*mut c_void) -> c_uint,
    plugin_feature_list_free: unsafe extern "C" fn(*mut GList),
    caps_from_string: unsafe extern "C" fn(*const c_char) -> *mut GstCaps,
}

// SAFETY: the table holds plain function pointers into libraries that stay
// loaded for the life of the process; GStreamer's calls are thread-safe.
unsafe impl Send for Gst {}
// SAFETY: as above; the table is never written after it is filled.
unsafe impl Sync for Gst {}

/// The process's GStreamer, opened and started on first use; `None` where
/// it is not installed or does not start.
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
        let app = Library::open(c"libgstapp-1.0.so.0")?;
        let gobject = Library::open(c"libgobject-2.0.so.0")?;
        let glib = Library::open(c"libglib-2.0.so.0")?;
        // SAFETY: each symbol is given its C signature from the GStreamer,
        // GObject and GLib headers.
        let table = unsafe {
            Gst {
                parse_launch: gst.get(c"gst_parse_launch")?,
                bin_get_by_name: gst.get(c"gst_bin_get_by_name")?,
                bin_iterate_recurse: gst.get(c"gst_bin_iterate_recurse")?,
                iterator_next: gst.get(c"gst_iterator_next")?,
                iterator_resync: gst.get(c"gst_iterator_resync")?,
                iterator_free: gst.get(c"gst_iterator_free")?,
                element_set_state: gst.get(c"gst_element_set_state")?,
                element_get_state: gst.get(c"gst_element_get_state")?,
                element_seek_simple: gst.get(c"gst_element_seek_simple")?,
                element_query_duration: gst.get(c"gst_element_query_duration")?,
                element_get_bus: gst.get(c"gst_element_get_bus")?,
                element_get_static_pad: gst.get(c"gst_element_get_static_pad")?,
                pad_get_current_caps: gst.get(c"gst_pad_get_current_caps")?,
                bus_pop: gst.get(c"gst_bus_pop")?,
                message_parse_error: gst.get(c"gst_message_parse_error")?,
                mini_object_unref: gst.get(c"gst_mini_object_unref")?,
                object_unref: gst.get(c"gst_object_unref")?,
                object_get_name: gst.get(c"gst_object_get_name")?,
                element_get_factory: gst.get(c"gst_element_get_factory")?,
                sample_get_buffer: gst.get(c"gst_sample_get_buffer")?,
                sample_get_caps: gst.get(c"gst_sample_get_caps")?,
                sample_get_segment: gst.get(c"gst_sample_get_segment")?,
                segment_to_stream_time: gst.get(c"gst_segment_to_stream_time")?,
                buffer_map: gst.get(c"gst_buffer_map")?,
                buffer_unmap: gst.get(c"gst_buffer_unmap")?,
                caps_get_structure: gst.get(c"gst_caps_get_structure")?,
                structure_get_name: gst.get(c"gst_structure_get_name")?,
                structure_get_int: gst.get(c"gst_structure_get_int")?,
                structure_get_fraction: gst.get(c"gst_structure_get_fraction")?,
                structure_get_string: gst.get(c"gst_structure_get_string")?,
                app_sink_try_pull_sample: app.get(c"gst_app_sink_try_pull_sample")?,
                app_sink_try_pull_preroll: app.get(c"gst_app_sink_try_pull_preroll")?,
                app_sink_is_eos: app.get(c"gst_app_sink_is_eos")?,
                app_src_push_buffer: app.get(c"gst_app_src_push_buffer")?,
                buffer_new_allocate: gst.get(c"gst_buffer_new_allocate")?,
                value_get_object: gobject.get(c"g_value_get_object")?,
                object_set: gobject.get(c"g_object_set")?,
                signal_connect_data: gobject.get(c"g_signal_connect_data")?,
                value_unset: gobject.get(c"g_value_unset")?,
                error_free: glib.get(c"g_error_free")?,
                free: glib.get(c"g_free")?,
                buffer_get_video_meta: Library::open(c"libgstvideo-1.0.so.0")
                    .and_then(|video| video.get(c"gst_buffer_get_video_meta")),
                element_factory_find: gst.get(c"gst_element_factory_find")?,
                element_factory_list_get_elements: gst
                    .get(c"gst_element_factory_list_get_elements")?,
                element_factory_list_filter: gst.get(c"gst_element_factory_list_filter")?,
                element_factory_list_is_type: gst.get(c"gst_element_factory_list_is_type")?,
                plugin_feature_get_rank: gst.get(c"gst_plugin_feature_get_rank")?,
                plugin_feature_list_free: gst.get(c"gst_plugin_feature_list_free")?,
                caps_from_string: gst.get(c"gst_caps_from_string")?,
            }
        };
        // SAFETY: the C signature of `gst_init_check`.
        let init: unsafe extern "C" fn(*mut c_int, *mut c_void, *mut *mut GError) -> c_int =
            unsafe { gst.get(c"gst_init_check")? };
        let mut error = ptr::null_mut();
        // SAFETY: no arguments to parse; an error, if any, is freed below.
        let started = unsafe { init(ptr::null_mut(), ptr::null_mut(), &mut error) } != 0;
        if !error.is_null() {
            // SAFETY: the error `gst_init_check` handed over.
            unsafe { (table.error_free)(error) };
        }
        started.then_some(table)
    }

    /// Whether an element factory named `name` is installed.
    fn has(&self, name: &str) -> bool {
        let Ok(name) = CString::new(name) else {
            return false;
        };
        // SAFETY: a lookup by a NUL-terminated name; the factory found is
        // let go at once.
        unsafe {
            let factory = (self.element_factory_find)(name.as_ptr());
            if factory.is_null() {
                return false;
            }
            (self.object_unref)(factory);
            true
        }
    }

    /// Where the decoder `decodebin` plugs first for a stream of `caps`
    /// decodes, as it picks one: of the elements it plugs from (ranked
    /// marginal or above) that take such caps, parsers aside, the highest
    /// ranked, the first by name where ranks tie. `None` where none takes
    /// them.
    fn first_decoder(&self, caps: &str) -> Option<Engine> {
        let caps = CString::new(caps).ok()?;
        // SAFETY: the caps and both lists are made here and let go once;
        // each factory is borrowed from the filtered list, which holds a
        // reference to it, while its rank, name and class are read.
        unsafe {
            let caps = (self.caps_from_string)(caps.as_ptr());
            if caps.is_null() {
                return None;
            }
            let all = (self.element_factory_list_get_elements)(FACTORY_DECODABLE, RANK_MARGINAL);
            let taking = (self.element_factory_list_filter)(all, caps, PAD_SINK, 0);
            (self.plugin_feature_list_free)(all);
            (self.mini_object_unref)(caps);
            let mut best: Option<(c_uint, Vec<u8>, bool)> = None;
            let mut node = taking;
            while !node.is_null() {
                let factory = (*node).data;
                node = (*node).next;
                if (self.element_factory_list_is_type)(factory, FACTORY_PARSER) != 0 {
                    continue;
                }
                let rank = (self.plugin_feature_get_rank)(factory);
                let named = (self.object_get_name)(factory);
                if named.is_null() {
                    continue;
                }
                let name = CStr::from_ptr(named).to_bytes().to_vec();
                (self.free)(named.cast());
                let ahead = best
                    .as_ref()
                    .is_none_or(|(r, n, _)| rank > *r || (rank == *r && name < *n));
                if ahead {
                    let hardware =
                        (self.element_factory_list_is_type)(factory, FACTORY_HARDWARE) != 0;
                    best = Some((rank, name, hardware));
                }
            }
            (self.plugin_feature_list_free)(taking);
            best.map(|(_, _, hardware)| {
                if hardware {
                    Engine::Hardware
                } else {
                    Engine::Software
                }
            })
        }
    }
}

/// How a picture of the caps last read is laid out and encoded.
#[derive(Debug, Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    wide: bool,
    matrix: YuvMatrix,
    full_range: bool,
    transfer: Transfer,
}

/// A picture pulled: its sample, its buffer mapped for reading.
struct Held {
    sample: *mut GstSample,
    buffer: *mut GstBuffer,
    map: MapInfo,
}

pub(crate) struct Decoder {
    gst: &'static Gst,
    pipeline: *mut GstElement,
    /// The source packets are pushed into, for a stream; null for a file.
    src: *mut GstElement,
    sink: *mut GstElement,
    bus: *mut GstBus,
    /// The format of the picture held, read from its caps.
    format: Format,
    /// A frame's length, which a seek starts that much early by.
    frame: Duration,
    held: Option<Held>,
}

// SAFETY: GStreamer's objects are thread-safe; the decoder's own state is
// reached only through `&mut self`.
unsafe impl Send for Decoder {}

impl Decoder {
    pub(crate) fn open(path: &Path) -> Result<(Decoder, VideoInfo), VideoError> {
        let location = path
            .to_str()
            .ok_or_else(|| VideoError::Open(format!("`{}` is not UTF-8", path.display())))?
            .replace('\\', "\\\\")
            .replace('"', "\\\"");
        let mut decoder = Decoder::launch(&format!(
            "filesrc location=\"{location}\" ! decodebin name=decode ! videoconvert \
             ! video/x-raw,format={{ NV12, P010_10LE }} \
             ! appsink name=sink sync=false max-buffers=4 enable-last-sample=false"
        ))?;
        let info = decoder.preroll()?;
        decoder.frame = info.frame_duration();
        decoder.set_state(STATE_PLAYING)?;
        Ok((decoder, info))
    }

    /// The pipeline `description` makes, its sink (and source, where it
    /// has one) found, libav's decoders kept to slice threads.
    fn launch(description: &str) -> Result<Decoder, VideoError> {
        let gst = gst().ok_or(VideoError::Unsupported)?;
        let description = CString::new(description)
            .map_err(|_| VideoError::Open("the path holds a NUL".into()))?;
        let mut error = ptr::null_mut();
        // SAFETY: a pipeline description; the error, if any, is read and
        // freed; the pipeline is owned by the decoder from here.
        let pipeline = unsafe { (gst.parse_launch)(description.as_ptr(), &mut error) };
        if !error.is_null() {
            // SAFETY: the error `gst_parse_launch` handed over.
            let why = unsafe { take_error(gst, error) };
            if !pipeline.is_null() {
                // SAFETY: a partial pipeline, ours to drop.
                unsafe { (gst.object_unref)(pipeline) };
            }
            return Err(VideoError::Open(why));
        }
        if pipeline.is_null() {
            return Err(VideoError::Unsupported);
        }
        // SAFETY: the pipeline is live; the source, sink and bus references
        // are the decoder's, released when it drops.
        let (src, sink, bus) = unsafe {
            (
                (gst.bin_get_by_name)(pipeline, c"src".as_ptr()),
                (gst.bin_get_by_name)(pipeline, c"sink".as_ptr()),
                (gst.element_get_bus)(pipeline),
            )
        };
        // SAFETY: the handler is a `deep-element-added` handler of the
        // pipeline's own signature, needing no data.
        unsafe {
            (gst.signal_connect_data)(
                pipeline,
                c"deep-element-added".as_ptr(),
                element_added as *const c_void,
                ptr::null_mut(),
                ptr::null(),
                0,
            );
        }
        let decoder = Decoder {
            gst,
            pipeline,
            src,
            sink,
            bus,
            format: Format {
                width: 0,
                height: 0,
                wide: false,
                matrix: YuvMatrix::Bt709,
                full_range: false,
                transfer: Transfer::Sdr,
            },
            frame: Duration::ZERO,
            held: None,
        };
        if sink.is_null() {
            return Err(VideoError::Unsupported);
        }
        Ok(decoder)
    }

    /// Takes the pipeline to paused, its first picture waiting in the sink,
    /// and reads what the stream is from it.
    fn preroll(&mut self) -> Result<VideoInfo, VideoError> {
        let gst = self.gst;
        self.set_state(STATE_PAUSED)?;
        // SAFETY: a wait on the pipeline's own state change.
        let changed = unsafe {
            (gst.element_get_state)(self.pipeline, ptr::null_mut(), ptr::null_mut(), PULL_WAIT)
        };
        if changed == STATE_CHANGE_FAILURE {
            return Err(VideoError::Open(self.bus_error().unwrap_or_else(|| {
                "the file holds no video GStreamer can decode".to_owned()
            })));
        }
        // SAFETY: the preroll sample is owned here and released after its
        // caps are read.
        let (structure, sample) = unsafe {
            let sample = (gst.app_sink_try_pull_preroll)(self.sink, PULL_WAIT);
            if sample.is_null() {
                return Err(VideoError::Open(
                    self.bus_error()
                        .unwrap_or_else(|| "the file holds no video".to_owned()),
                ));
            }
            let caps = (gst.sample_get_caps)(sample);
            self.read_caps(caps);
            (
                (!caps.is_null()).then(|| (gst.caps_get_structure)(caps, 0)),
                sample,
            )
        };
        let mut frame_rate = 0.0;
        if let Some(structure) = structure.filter(|s| !s.is_null()) {
            let (mut n, mut d) = (0, 1);
            // SAFETY: a read of the sample's caps, alive with the sample.
            if unsafe {
                (gst.structure_get_fraction)(structure, c"framerate".as_ptr(), &mut n, &mut d)
            } != 0
                && n > 0
                && d > 0
            {
                frame_rate = f64::from(n) / f64::from(d);
            }
        }
        // SAFETY: the sample pulled above, released once.
        unsafe { (gst.mini_object_unref)(sample) };
        let mut ns = 0i64;
        // SAFETY: a duration query of the paused pipeline.
        let duration =
            if unsafe { (gst.element_query_duration)(self.pipeline, FORMAT_TIME, &mut ns) } != 0
                && ns > 0
            {
                Duration::from_nanos(ns as u64)
            } else {
                Duration::ZERO
            };
        let format = self.format;
        Ok(VideoInfo {
            width: format.width,
            height: format.height,
            frame_rate,
            duration,
            frames: VideoInfo::whole_frames(duration, frame_rate),
            // SAFETY: the pipeline is prerolled, its elements in place.
            codec: unsafe { self.codec() },
            transfer: format.transfer,
            bit_depth: if format.wide { 10 } else { 8 },
        })
    }

    /// The codec of the stream `decodebin` decodes: the caps of the first
    /// element inside it taking coded video.
    ///
    /// # Safety
    ///
    /// The pipeline is prerolled.
    unsafe fn codec(&self) -> Codec {
        let gst = self.gst;
        // SAFETY: the bin is the pipeline's, found by the name given it;
        // each element the iterator hands over is borrowed from its value,
        // each pad and caps reference taken is released.
        unsafe {
            let bin = (gst.bin_get_by_name)(self.pipeline, c"decode".as_ptr());
            if bin.is_null() {
                return Codec::Other;
            }
            let it = (gst.bin_iterate_recurse)(bin);
            let mut found = Codec::Other;
            let mut value = GValue {
                kind: 0,
                data: [0; 2],
            };
            loop {
                match (gst.iterator_next)(it, &mut value) {
                    ITERATOR_OK => {
                        let element = (gst.value_get_object)(&value);
                        let pad = (gst.element_get_static_pad)(element, c"sink".as_ptr());
                        if !pad.is_null() {
                            let caps = (gst.pad_get_current_caps)(pad);
                            if !caps.is_null() {
                                let structure = (gst.caps_get_structure)(caps, 0);
                                let name = (gst.structure_get_name)(structure);
                                if !name.is_null() {
                                    found = codec_of(CStr::from_ptr(name).to_bytes());
                                }
                                (gst.mini_object_unref)(caps);
                            }
                            (gst.object_unref)(pad);
                        }
                        (gst.value_unset)(&mut value);
                        if found != Codec::Other {
                            break;
                        }
                    }
                    ITERATOR_RESYNC => (gst.iterator_resync)(it),
                    _ => break,
                }
            }
            (gst.iterator_free)(it);
            (gst.object_unref)(bin);
            found
        }
    }

    pub(crate) fn rewind(&mut self, to: Duration) -> Result<(), VideoError> {
        self.release();
        let at = to.saturating_sub(self.frame);
        // SAFETY: a flushing seek of the playing pipeline.
        let sought = unsafe {
            (self.gst.element_seek_simple)(
                self.pipeline,
                FORMAT_TIME,
                SEEK_FLAG_FLUSH | SEEK_FLAG_KEY_UNIT | SEEK_FLAG_SNAP_BEFORE,
                at.as_nanos() as i64,
            )
        };
        if sought == 0 {
            return Err(VideoError::Decode("the pipeline did not seek".into()));
        }
        Ok(())
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        match self.pull(PULL_WAIT)? {
            Pulled::Picture(pts) => Ok(Some(pts)),
            Pulled::End => Ok(None),
            Pulled::Nothing => Err(VideoError::Decode("the pipeline stalled".into())),
        }
    }

    /// The next picture, waiting up to `wait` nanoseconds for it.
    fn pull(&mut self, wait: u64) -> Result<Pulled, VideoError> {
        self.release();
        let gst = self.gst;
        // SAFETY: a pull from the pipeline's sink; the sample is held, its
        // buffer mapped, until released.
        unsafe {
            let sample = (gst.app_sink_try_pull_sample)(self.sink, wait);
            if sample.is_null() {
                if let Some(why) = self.bus_error() {
                    return Err(VideoError::Decode(why));
                }
                if (gst.app_sink_is_eos)(self.sink) != 0 {
                    return Ok(Pulled::End);
                }
                return Ok(Pulled::Nothing);
            }
            self.read_caps((gst.sample_get_caps)(sample));
            let buffer = (gst.sample_get_buffer)(sample);
            let mut map = no_map();
            if buffer.is_null() || (gst.buffer_map)(buffer, &mut map, MAP_READ) == 0 {
                (gst.mini_object_unref)(sample);
                return Err(VideoError::Decode("a picture could not be mapped".into()));
            }
            // The buffer's time is on its segment's clock — a container's
            // edit list starts it late — so it is taken to stream time,
            // which seeks are made in.
            let mut pts = (*buffer.cast::<Buffer>()).pts;
            let segment = (gst.sample_get_segment)(sample);
            if pts != CLOCK_TIME_NONE && !segment.is_null() {
                let stream = (gst.segment_to_stream_time)(segment, FORMAT_TIME, pts);
                if stream != CLOCK_TIME_NONE {
                    pts = stream;
                }
            }
            self.held = Some(Held {
                sample,
                buffer,
                map,
            });
            Ok(Pulled::Picture(if pts == CLOCK_TIME_NONE {
                Duration::ZERO
            } else {
                Duration::from_nanos(pts)
            }))
        }
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        let held = self.held.as_ref()?;
        let f = self.format;
        // SAFETY: the buffer is mapped for reading while held.
        let bytes = unsafe { std::slice::from_raw_parts(held.map.data, held.map.size) };
        let bytes_per = if f.wide { 2 } else { 1 };
        // Where the planes lie: as the buffer's metadata says, else as
        // GStreamer lays out a picture without it.
        // SAFETY: the metadata, if any, is the held buffer's.
        let meta = self
            .gst
            .buffer_get_video_meta
            .map(|get| unsafe { get(held.buffer) })
            .filter(|m| !m.is_null())
            // SAFETY: as above; the metadata lives with the buffer.
            .map(|m| unsafe { &*m });
        let (offsets, strides) = match meta {
            Some(m) if m.n_planes >= 2 => (
                [m.offset[0], m.offset[1]],
                [m.stride[0] as usize, m.stride[1] as usize],
            ),
            _ => {
                let stride = (f.width as usize * bytes_per).next_multiple_of(4);
                let rows = (f.height as usize).next_multiple_of(2);
                ([0, stride * rows], [stride, stride])
            }
        };
        let (rows, chroma_rows) = (f.height as usize, (f.height as usize).div_ceil(2));
        let y = bytes.get(offsets[0]..offsets[0] + strides[0] * rows)?;
        let uv = bytes.get(offsets[1]..offsets[1] + strides[1] * chroma_rows)?;
        Some(Nv12 {
            width: f.width,
            height: f.height,
            y,
            y_stride: strides[0],
            uv,
            uv_stride: strides[1],
            matrix: f.matrix,
            full_range: f.full_range,
            left_chroma: true,
            wide: f.wide,
            transfer: f.transfer,
        })
    }

    /// Reads the format `caps` give.
    ///
    /// # Safety
    ///
    /// `caps` is null or the caps of a sample alive now.
    unsafe fn read_caps(&mut self, caps: *mut GstCaps) {
        if caps.is_null() {
            return;
        }
        let gst = self.gst;
        // SAFETY: reads of the caller's caps into locals.
        unsafe {
            let structure = (gst.caps_get_structure)(caps, 0);
            let (mut w, mut h) = (0, 0);
            (gst.structure_get_int)(structure, c"width".as_ptr(), &mut w);
            (gst.structure_get_int)(structure, c"height".as_ptr(), &mut h);
            let text = |name: &CStr| {
                let s = (gst.structure_get_string)(structure, name.as_ptr());
                (!s.is_null()).then(|| CStr::from_ptr(s).to_bytes())
            };
            let wide = text(c"format") == Some(b"P010_10LE");
            let (matrix, full_range, transfer) = colors(text(c"colorimetry"), h as u32);
            self.format = Format {
                width: w.max(0) as u32,
                height: h.max(0) as u32,
                wide,
                matrix,
                full_range,
                transfer,
            };
        }
    }

    /// The first error the bus holds, its other messages let go.
    fn bus_error(&self) -> Option<String> {
        let gst = self.gst;
        let mut first = None;
        // SAFETY: messages popped from the pipeline's bus are owned here
        // and released after they are read.
        unsafe {
            loop {
                let message = (gst.bus_pop)(self.bus);
                if message.is_null() {
                    break;
                }
                if (*message).kind == MESSAGE_ERROR && first.is_none() {
                    let (mut error, mut debug) = (ptr::null_mut(), ptr::null_mut());
                    (gst.message_parse_error)(message, &mut error, &mut debug);
                    if !debug.is_null() {
                        (gst.free)(debug.cast());
                    }
                    first = Some(take_error(gst, error));
                }
                (gst.mini_object_unref)(message.cast());
            }
        }
        first
    }

    /// Lets go of the picture held, if any.
    fn release(&mut self) {
        if let Some(mut held) = self.held.take() {
            // SAFETY: the buffer was mapped by `advance` and is unmapped
            // once, before its sample is released.
            unsafe {
                (self.gst.buffer_unmap)(held.buffer, &mut held.map);
                (self.gst.mini_object_unref)(held.sample);
            }
        }
    }

    fn set_state(&self, state: c_uint) -> Result<(), VideoError> {
        // SAFETY: a state change of the pipeline the decoder owns.
        if unsafe { (self.gst.element_set_state)(self.pipeline, state) } == STATE_CHANGE_FAILURE {
            return Err(VideoError::Open(
                self.bus_error()
                    .unwrap_or_else(|| "the pipeline would not start".to_owned()),
            ));
        }
        Ok(())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.release();
        let gst = self.gst;
        // SAFETY: the pipeline is stopped before its references — the
        // sink's, the bus's and its own — are released, each once.
        unsafe {
            (gst.element_set_state)(self.pipeline, STATE_NULL);
            if !self.src.is_null() {
                (gst.object_unref)(self.src);
            }
            if !self.sink.is_null() {
                (gst.object_unref)(self.sink);
            }
            if !self.bus.is_null() {
                (gst.object_unref)(self.bus);
            }
            (gst.object_unref)(self.pipeline);
        }
    }
}

/// What a pull from the sink came back with.
enum Pulled {
    Picture(Duration),
    /// Nothing within the wait.
    Nothing,
    End,
}

/// A stream's packets pushed into `appsrc ! parse ! decodebin`, decoded as
/// they come (the source is live, so libav's decoders take slice threads,
/// not frames), the sink pulled as pictures are asked for.
pub(crate) struct Stream {
    decoder: Decoder,
    codec: Codec,
    /// The stream's parameter sets, which lead the first packet.
    sets: Option<ParameterSets>,
    transfer: Transfer,
    matrix: YuvMatrix,
}

impl Stream {
    pub(crate) fn new(f: &super::stream::StreamFormat) -> Result<Stream, VideoError> {
        let (caps, parse) = coded(f.codec).ok_or(VideoError::Unsupported)?;
        // An AV1 stream's caps carry its configuration record, the
        // sequence header in it, as MP4 does.
        let caps = if f.codec == Codec::Av1 {
            let record = obu::av1_config(&f.sets.sps).ok_or_else(|| {
                VideoError::Decode("a sequence header that does not parse".into())
            })?;
            format!("{caps},codec_data=(buffer){}", hex(&record))
        } else {
            caps.to_owned()
        };
        let raw = if f.wide() { "P010_10LE" } else { "NV12" };
        let decoder = Decoder::launch(&format!(
            "appsrc name=src is-live=true format=time caps=\"{caps}\" ! {parse} \
             ! decodebin name=decode ! videoconvert ! video/x-raw,format={raw} \
             ! appsink name=sink sync=false max-buffers=8 enable-last-sample=false"
        ))?;
        if decoder.src.is_null() {
            return Err(VideoError::Unsupported);
        }
        decoder.set_state(STATE_PLAYING)?;
        Ok(Stream {
            decoder,
            codec: f.codec,
            sets: Some(f.sets.clone()),
            transfer: f.transfer,
            matrix: if f.wide() {
                YuvMatrix::Bt2020
            } else {
                YuvMatrix::Bt709
            },
        })
    }

    pub(crate) fn push(&mut self, packet: &crate::Packet) -> Result<(), VideoError> {
        // A pipeline that failed takes packets and does nothing with them.
        if let Some(why) = self.decoder.bus_error() {
            return Err(VideoError::Decode(why));
        }
        let sets = self.sets.take();
        let bytes = match self.codec {
            Codec::Av1 => av1_unit(&packet.data, sets.as_ref()),
            _ => nal::annex_b(&packet.data, sets.as_ref()),
        };
        self.send(&bytes, packet.pts)
    }

    /// `bytes` into the source as one buffer, at `pts`.
    fn send(&mut self, bytes: &[u8], pts: Duration) -> Result<(), VideoError> {
        let gst = self.decoder.gst;
        // SAFETY: a new buffer of `bytes.len()` is filled while mapped for
        // writing, stamped, and handed to the source, which takes it.
        unsafe {
            let buffer = (gst.buffer_new_allocate)(ptr::null_mut(), bytes.len(), ptr::null_mut());
            if buffer.is_null() {
                return Err(VideoError::Decode("no buffer for a packet".into()));
            }
            let mut map = no_map();
            if (gst.buffer_map)(buffer, &mut map, MAP_WRITE) == 0 {
                (gst.mini_object_unref)(buffer);
                return Err(VideoError::Decode(
                    "a packet's buffer could not be mapped".into(),
                ));
            }
            ptr::copy_nonoverlapping(bytes.as_ptr(), map.data, bytes.len());
            (gst.buffer_unmap)(buffer, &mut map);
            (*buffer.cast::<Buffer>()).pts = pts.as_nanos().min(u128::from(u64::MAX - 1)) as u64;
            // The flow return: anything but OK (0) means the pipeline
            // stopped.
            if (gst.app_src_push_buffer)(self.decoder.src, buffer) != 0 {
                return Err(VideoError::Decode(
                    self.decoder
                        .bus_error()
                        .unwrap_or_else(|| "the pipeline took no packet".to_owned()),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn advance(
        &mut self,
        deadline: std::time::Instant,
    ) -> Result<Option<Duration>, VideoError> {
        let wait = deadline.saturating_duration_since(std::time::Instant::now());
        match self.decoder.pull(wait.as_nanos() as u64)? {
            Pulled::Picture(pts) => {
                // The stream's own colours, whatever its headers say.
                self.decoder.format.transfer = self.transfer;
                self.decoder.format.matrix = self.matrix;
                Ok(Some(pts))
            }
            Pulled::Nothing => Ok(None),
            Pulled::End => Err(VideoError::Decode("the stream ended".into())),
        }
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        self.decoder.picture()
    }
}

/// `GstLibAVVidDecThreadType`'s slice threading.
const THREADS_SLICE: c_uint = 2;

/// Keeps libav's software decoders from threading across frames as they
/// join the pipeline: after a flushing seek, a frame-threaded decoder of
/// GStreamer's loses a picture or two whose buffers it cannot match back to
/// their frames, so a seek would land a frame late. Slice threads keep
/// what parallelism the stream's slices allow.
unsafe extern "C" fn element_added(
    _bin: *mut GstElement,
    _sub_bin: *mut GstElement,
    element: *mut GstElement,
    _data: *mut c_void,
) {
    let Some(gst) = gst() else {
        return;
    };
    // SAFETY: the element is alive for the signal; its factory is borrowed
    // and its name copied out and freed.
    unsafe {
        let factory = (gst.element_get_factory)(element);
        if factory.is_null() {
            return;
        }
        let name = (gst.object_get_name)(factory);
        if name.is_null() {
            return;
        }
        let libav = CStr::from_ptr(name).to_bytes().starts_with(b"avdec_");
        (gst.free)(name.cast());
        if libav {
            (gst.object_set)(
                element,
                c"thread-type".as_ptr(),
                THREADS_SLICE,
                ptr::null::<c_char>(),
            );
        }
    }
}

/// An empty mapping, filled by `gst_buffer_map`.
fn no_map() -> MapInfo {
    MapInfo {
        memory: ptr::null_mut(),
        flags: 0,
        data: ptr::null_mut(),
        size: 0,
        maxsize: 0,
        user_data: [ptr::null_mut(); 4],
        reserved: [ptr::null_mut(); 4],
    }
}

/// The caps a stream of `codec` is pushed in as, and the parser they go
/// through.
fn coded(codec: Codec) -> Option<(&'static str, &'static str)> {
    match codec {
        Codec::H264 => Some((
            "video/x-h264,stream-format=byte-stream,alignment=au",
            "h264parse",
        )),
        Codec::Hevc => Some((
            "video/x-h265,stream-format=byte-stream,alignment=au",
            "h265parse",
        )),
        Codec::Av1 => Some((
            "video/x-av1,stream-format=obu-stream,alignment=tu",
            "av1parse",
        )),
        _ => None,
    }
}

/// The AV1 temporal unit `data` (OBUs each with its size) as GStreamer's
/// parser takes one: behind a temporal delimiter, led by the sequence
/// header `sets` holds where it brings none of its own.
fn av1_unit(data: &[u8], sets: Option<&ParameterSets>) -> Vec<u8> {
    /// A temporal delimiter OBU, with its size of nothing.
    const DELIMITER: [u8; 2] = [0x12, 0x00];
    let header = sets
        .filter(|_| obu::sequence_header(data).is_none())
        .map_or(&[][..], |s| s.sps.as_slice());
    let mut out = Vec::with_capacity(DELIMITER.len() + header.len() + data.len());
    out.extend_from_slice(&DELIMITER);
    out.extend_from_slice(header);
    out.extend_from_slice(data);
    out
}

/// `bytes` in hexadecimal, as caps write a buffer.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Where this device decodes `codec`'s live streams: where the decoder
/// `decodebin` plugs first for them does, the stream's parser installed
/// too. Any caps of the codec are asked for, as `decodebin`'s own parser
/// hands a decoder the stream in whatever form it takes.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    let (_, parse) = coded(codec)?;
    let gst = gst()?;
    if !gst.has(parse) || !gst.has("decodebin") {
        return None;
    }
    let media = match codec {
        Codec::H264 => "video/x-h264",
        Codec::Hevc => "video/x-h265",
        _ => "video/x-av1",
    };
    gst.first_decoder(media)
}

/// `error`'s message, the error freed.
///
/// # Safety
///
/// `error` is null or a `GError` the caller owns.
unsafe fn take_error(gst: &Gst, error: *mut GError) -> String {
    if error.is_null() {
        return "GStreamer failed".to_owned();
    }
    // SAFETY: the caller's error, read and then freed once.
    unsafe {
        let text = if (*error).message.is_null() {
            "GStreamer failed".to_owned()
        } else {
            CStr::from_ptr((*error).message)
                .to_string_lossy()
                .into_owned()
        };
        (gst.error_free)(error);
        text
    }
}

/// The codec coded caps named `name` carry.
fn codec_of(name: &[u8]) -> Codec {
    match name {
        b"video/x-h264" => Codec::H264,
        b"video/x-h265" => Codec::Hevc,
        b"video/x-vp8" => Codec::Vp8,
        b"video/x-vp9" => Codec::Vp9,
        b"video/x-av1" => Codec::Av1,
        _ => Codec::Other,
    }
}

/// The matrix, range and transfer raw caps' `colorimetry` names, for a
/// picture `height` rows tall where it names none.
fn colors(colorimetry: Option<&[u8]>, height: u32) -> (YuvMatrix, bool, Transfer) {
    let by_height = if height >= 720 {
        YuvMatrix::Bt709
    } else {
        YuvMatrix::Bt601
    };
    match colorimetry {
        Some(b"bt601" | b"smpte170m") => (YuvMatrix::Bt601, false, Transfer::Sdr),
        Some(b"bt709" | b"smpte240m") => (YuvMatrix::Bt709, false, Transfer::Sdr),
        Some(b"bt2020" | b"bt2020-10") => (YuvMatrix::Bt2020, false, Transfer::Sdr),
        Some(b"bt2100-pq") => (YuvMatrix::Bt2020, false, Transfer::Pq),
        Some(b"bt2100-hlg") => (YuvMatrix::Bt2020, false, Transfer::Hlg),
        Some(b"jpeg") => (YuvMatrix::Bt601, true, Transfer::Sdr),
        // Range, matrix, transfer and primaries by GStreamer's numbers.
        Some(fields) => {
            let mut parts = fields.split(|&b| b == b':');
            let (range, matrix, transfer) = (parts.next(), parts.next(), parts.next());
            let matrix = match matrix {
                Some(b"3" | b"5") => YuvMatrix::Bt709,
                Some(b"4") => YuvMatrix::Bt601,
                Some(b"6") => YuvMatrix::Bt2020,
                _ => by_height,
            };
            let transfer = match transfer {
                Some(b"14") => Transfer::Pq,
                Some(b"15") => Transfer::Hlg,
                _ => Transfer::Sdr,
            };
            (matrix, range == Some(b"1"), transfer)
        }
        None => (by_height, false, Transfer::Sdr),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorimetry_names_the_matrix_and_transfer() {
        assert_eq!(
            colors(Some(b"bt2100-pq"), 1080),
            (YuvMatrix::Bt2020, false, Transfer::Pq)
        );
        assert_eq!(
            colors(Some(b"1:4:0:0"), 480),
            (YuvMatrix::Bt601, true, Transfer::Sdr)
        );
        assert_eq!(
            colors(Some(b"2:6:15:9"), 2160),
            (YuvMatrix::Bt2020, false, Transfer::Hlg)
        );
        assert_eq!(colors(None, 240).0, YuvMatrix::Bt601);
        assert_eq!(codec_of(b"video/x-h265"), Codec::Hevc);
    }

    #[test]
    fn an_av1_unit_goes_in_behind_a_delimiter_and_its_header() {
        // A 320×180 sequence header OBU, then a key frame OBU, each with
        // its size.
        let header = [
            0x0a, 0x0e, 0x00, 0x00, 0x00, 0x42, 0x1e, 0x7f, 0x66, 0x01, 0x3c, 0x08, 0x08, 0x08,
            0x08, 0x20,
        ];
        let key = [0x32, 0x02, 0x10, 0xaa];
        let sets = ParameterSets::from_obus(&header).unwrap();
        assert_eq!(
            av1_unit(&key, Some(&sets)),
            [&[0x12, 0x00][..], &header, &key].concat()
        );
        let whole = [&header[..], &key].concat();
        assert_eq!(
            av1_unit(&whole, Some(&sets)),
            [&[0x12, 0x00][..], &whole].concat()
        );
        assert_eq!(av1_unit(&key, None), [&[0x12, 0x00][..], &key].concat());
        assert_eq!(hex(&[0x81, 0x0a]), "810a");
        assert!(coded(Codec::Vp9).is_none());
    }
}
