//! Decoding and encoding on Linux and the BSDs: GStreamer, loaded at run
//! time. A reader reads the bytes in place through an `appsrc` that seeks
//! within them, decodes with whatever `decodebin` finds installed, and
//! pulls `f32` interleaved samples at the file's own rate and channels from
//! an `appsink`. A writer pushes samples into an `appsrc` that an installed
//! AAC encoder and the MPEG-4 muxer write to a file. Without GStreamer only
//! WAV is read and written.

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use crate::decode::Decode;
use crate::{Error, Result};

type Opaque = c_void;

#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

/// The start of `GstMiniObject`.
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

/// The start of `GstMessage`, as far as its kind.
#[repr(C)]
struct Message {
    mini_object: MiniObject,
    kind: c_int,
}

/// The start of `GstBuffer`, as far as its duration.
#[repr(C)]
struct Buffer {
    mini_object: MiniObject,
    pool: *mut c_void,
    pts: u64,
    dts: u64,
    duration: u64,
}

#[repr(C)]
struct MapInfo {
    memory: *mut Opaque,
    flags: c_uint,
    data: *mut u8,
    size: usize,
    maxsize: usize,
    user_data: [*mut c_void; 4],
    reserved: [*mut c_void; 4],
}

type NeedData = unsafe extern "C" fn(*mut Opaque, c_uint, *mut c_void);
type EnoughData = unsafe extern "C" fn(*mut Opaque, *mut c_void);
type SeekData = unsafe extern "C" fn(*mut Opaque, u64, *mut c_void) -> c_int;
type Notify = unsafe extern "C" fn(*mut c_void);

#[repr(C)]
struct AppSrcCallbacks {
    need_data: Option<NeedData>,
    enough_data: Option<EnoughData>,
    seek_data: Option<SeekData>,
    reserved: [*mut c_void; 4],
}

library! {
    /// libgstreamer's entry points, as used.
    struct Gst in "libgstreamer-1.0.so.0" {
        gst_init_check: fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> c_int;
        gst_element_factory_find: fn(*const c_char) -> *mut Opaque;
        gst_buffer_new_allocate: fn(*mut Opaque, usize, *mut Opaque) -> *mut Opaque;
        gst_parse_launch: fn(*const c_char, *mut *mut GError) -> *mut Opaque;
        gst_bin_get_by_name: fn(*mut Opaque, *const c_char) -> *mut Opaque;
        gst_element_set_state: fn(*mut Opaque, c_int) -> c_int;
        gst_element_get_bus: fn(*mut Opaque) -> *mut Opaque;
        gst_element_query_duration: fn(*mut Opaque, c_int, *mut i64) -> c_int;
        gst_element_seek_simple: fn(*mut Opaque, c_int, c_int, i64) -> c_int;
        gst_bus_timed_pop_filtered: fn(*mut Opaque, u64, c_int) -> *mut Opaque;
        gst_message_parse_error: fn(*mut Opaque, *mut *mut GError, *mut *mut c_char);
        gst_mini_object_unref: fn(*mut Opaque);
        gst_object_unref: fn(*mut Opaque);
        gst_buffer_new_wrapped_full: fn(c_int, *mut c_void, usize, usize, usize, *mut c_void, Option<Notify>) -> *mut Opaque;
        gst_buffer_map: fn(*mut Opaque, *mut MapInfo, c_int) -> c_int;
        gst_buffer_unmap: fn(*mut Opaque, *mut MapInfo);
        gst_sample_get_buffer: fn(*mut Opaque) -> *mut Opaque;
        gst_sample_get_caps: fn(*mut Opaque) -> *mut Opaque;
        gst_caps_get_structure: fn(*mut Opaque, c_uint) -> *mut Opaque;
        gst_structure_get_int: fn(*mut Opaque, *const c_char, *mut c_int) -> c_int;
    }
}

library! {
    /// libgstapp's entry points, as used.
    struct GstApp in "libgstapp-1.0.so.0" {
        gst_app_src_set_callbacks: fn(*mut Opaque, *mut AppSrcCallbacks, *mut c_void, Option<Notify>);
        gst_app_src_set_size: fn(*mut Opaque, i64);
        gst_app_src_push_buffer: fn(*mut Opaque, *mut Opaque) -> c_int;
        gst_app_src_end_of_stream: fn(*mut Opaque) -> c_int;
        gst_app_sink_try_pull_sample: fn(*mut Opaque, u64) -> *mut Opaque;
        gst_app_sink_try_pull_preroll: fn(*mut Opaque, u64) -> *mut Opaque;
        gst_app_sink_is_eos: fn(*mut Opaque) -> c_int;
    }
}

library! {
    /// GLib's entry points, as used.
    struct Glib in "libglib-2.0.so.0" {
        g_error_free: fn(*mut GError);
        g_free: fn(*mut c_void);
    }
}

struct Libraries {
    gst: Gst,
    app: GstApp,
    glib: Glib,
}

const STATE_NULL: c_int = 1;
const STATE_PAUSED: c_int = 3;
const STATE_PLAYING: c_int = 4;
const STATE_CHANGE_FAILURE: c_int = 0;
const FORMAT_TIME: c_int = 3;
const SEEK_FLAG_FLUSH: c_int = 1;
const SEEK_FLAG_ACCURATE: c_int = 2;
const MESSAGE_EOS: c_int = 1;
const MESSAGE_ERROR: c_int = 1 << 1;
const MAP_READ: c_int = 1;
const MAP_WRITE: c_int = 2;
const MEMORY_FLAG_READONLY: c_int = 1 << 1;
/// How long a block may take to decode before the reader gives up.
const PATIENCE: u64 = 10_000_000_000;
/// How long the reader waits for a block before it looks for an error.
const STEP: u64 = 20_000_000;
/// The bytes pushed at a time when the source is not told how many.
const CHUNK: usize = 64 * 1024;

const PIPELINE: &CStr = c"appsrc name=source stream-type=random-access format=bytes \
    ! decodebin ! audioconvert ! audio/x-raw,format=F32LE,layout=interleaved \
    ! appsink name=sink sync=false max-buffers=4";

fn libraries() -> Option<&'static Libraries> {
    static LIBRARIES: OnceLock<Option<Libraries>> = OnceLock::new();
    LIBRARIES
        .get_or_init(|| {
            let libraries = Libraries {
                gst: Gst::load()?,
                app: GstApp::load()?,
                glib: Glib::load()?,
            };
            // SAFETY: GStreamer may be initialized more than once; no
            // arguments are passed, and an error is freed.
            unsafe {
                let mut error = ptr::null_mut();
                if (libraries.gst.gst_init_check)(ptr::null_mut(), ptr::null_mut(), &mut error) == 0
                {
                    if !error.is_null() {
                        (libraries.glib.g_error_free)(error);
                    }
                    return None;
                }
            }
            Some(libraries)
        })
        .as_ref()
}

/// The bytes the source reads, and where it reads next.
struct Source {
    libraries: &'static Libraries,
    bytes: Arc<[u8]>,
    offset: AtomicU64,
}

/// Lets go the bytes a pushed buffer held.
unsafe extern "C" fn release(held: *mut c_void) {
    // SAFETY: `held` is the `Arc` boxed for the buffer in `need_data`.
    drop(unsafe { Box::from_raw(held.cast::<Arc<[u8]>>()) });
}

/// Pushes the next bytes, wrapped in place, or the end.
unsafe extern "C" fn need_data(source: *mut Opaque, length: c_uint, data: *mut c_void) {
    // SAFETY: `data` is the reader's boxed `Source`, alive until the
    // pipeline is torn down; the buffer wraps bytes that the `Arc` boxed
    // into it keeps alive, read-only.
    unsafe {
        let this = &*data.cast::<Source>();
        let lib = this.libraries;
        let len = this.bytes.len();
        let start = usize::try_from(this.offset.load(Ordering::Relaxed))
            .unwrap_or(len)
            .min(len);
        if start == len {
            (lib.app.gst_app_src_end_of_stream)(source);
            return;
        }
        let wanted = if length == c_uint::MAX || length == 0 {
            CHUNK
        } else {
            length as usize
        };
        let n = wanted.min(len - start);
        let held = Box::into_raw(Box::new(Arc::clone(&this.bytes)));
        let buffer = (lib.gst.gst_buffer_new_wrapped_full)(
            MEMORY_FLAG_READONLY,
            this.bytes.as_ptr().cast_mut().cast(),
            len,
            start,
            n,
            held.cast(),
            Some(release),
        );
        if buffer.is_null() {
            release(held.cast());
            (lib.app.gst_app_src_end_of_stream)(source);
            return;
        }
        this.offset.store((start + n) as u64, Ordering::Relaxed);
        (lib.app.gst_app_src_push_buffer)(source, buffer);
    }
}

unsafe extern "C" fn seek_data(_source: *mut Opaque, offset: u64, data: *mut c_void) -> c_int {
    // SAFETY: as in `need_data`.
    let this = unsafe { &*data.cast::<Source>() };
    this.offset.store(offset, Ordering::Relaxed);
    1
}

/// A file's sound, decoded by GStreamer.
pub(crate) struct Reader {
    libraries: &'static Libraries,
    pipeline: *mut Opaque,
    sink: *mut Opaque,
    appsrc: *mut Opaque,
    bus: *mut Opaque,
    source: *mut Source,
    channels: u16,
    sample_rate: u32,
    frames: Option<u64>,
    /// Decoded and not yet read.
    left: Vec<f32>,
    taken: usize,
}

// SAFETY: GStreamer's objects may be used from any thread; the reader is
// used by one at a time, through `&mut self`.
unsafe impl Send for Reader {}

pub(crate) fn decoder(bytes: Arc<[u8]>) -> Result<Box<dyn Decode>> {
    let libraries = libraries()
        .ok_or_else(|| Error::Format("GStreamer is not installed: only WAV is read".into()))?;
    let lib = libraries;
    let size = bytes.len() as i64;
    let source = Box::into_raw(Box::new(Source {
        libraries,
        bytes,
        offset: AtomicU64::new(0),
    }));
    let mut reader = Reader {
        libraries,
        pipeline: ptr::null_mut(),
        sink: ptr::null_mut(),
        appsrc: ptr::null_mut(),
        bus: ptr::null_mut(),
        source,
        channels: 0,
        sample_rate: 0,
        frames: None,
        left: Vec::new(),
        taken: 0,
    };
    // SAFETY: each object is checked before use and released by `Reader`'s
    // drop; the source's callbacks read the boxed `Source`, freed only
    // after the pipeline is torn down.
    unsafe {
        let mut error = ptr::null_mut();
        reader.pipeline = (lib.gst.gst_parse_launch)(PIPELINE.as_ptr(), &mut error);
        if !error.is_null() {
            let said = said(lib, error);
            if reader.pipeline.is_null() {
                return Err(Error::Format(format!("GStreamer's pipeline: {said}")));
            }
        }
        if reader.pipeline.is_null() {
            return Err(Error::Format(
                "GStreamer's pipeline could not be made".into(),
            ));
        }
        reader.appsrc = (lib.gst.gst_bin_get_by_name)(reader.pipeline, c"source".as_ptr());
        reader.sink = (lib.gst.gst_bin_get_by_name)(reader.pipeline, c"sink".as_ptr());
        reader.bus = (lib.gst.gst_element_get_bus)(reader.pipeline);
        if reader.appsrc.is_null() || reader.sink.is_null() || reader.bus.is_null() {
            return Err(Error::Format(
                "GStreamer's pipeline is missing parts".into(),
            ));
        }
        (lib.app.gst_app_src_set_size)(reader.appsrc, size);
        let mut callbacks = AppSrcCallbacks {
            need_data: Some(need_data),
            enough_data: None,
            seek_data: Some(seek_data),
            reserved: [ptr::null_mut(); 4],
        };
        (lib.app.gst_app_src_set_callbacks)(reader.appsrc, &mut callbacks, source.cast(), None);
        if (lib.gst.gst_element_set_state)(reader.pipeline, STATE_PAUSED) == STATE_CHANGE_FAILURE {
            return Err(reader.failure("GStreamer could not start"));
        }
        let preroll = reader.pull(lib.app.gst_app_sink_try_pull_preroll);
        let Some(preroll) = preroll? else {
            return Err(Error::Format("GStreamer found no sound in it".into()));
        };
        let caps = (lib.gst.gst_sample_get_caps)(preroll);
        let structure = if caps.is_null() {
            ptr::null_mut()
        } else {
            (lib.gst.gst_caps_get_structure)(caps, 0)
        };
        let (mut rate, mut channels) = (0, 0);
        if !structure.is_null() {
            (lib.gst.gst_structure_get_int)(structure, c"rate".as_ptr(), &mut rate);
            (lib.gst.gst_structure_get_int)(structure, c"channels".as_ptr(), &mut channels);
        }
        (lib.gst.gst_mini_object_unref)(preroll);
        if rate <= 0 || channels <= 0 {
            return Err(Error::Format("GStreamer gave no rate or channels".into()));
        }
        reader.sample_rate = rate as u32;
        reader.channels = channels.min(i32::from(u16::MAX)) as u16;
        let mut duration = 0i64;
        if (lib.gst.gst_element_query_duration)(reader.pipeline, FORMAT_TIME, &mut duration) != 0
            && duration > 0
        {
            reader.frames =
                Some((duration as u128 * u128::from(reader.sample_rate) / 1_000_000_000) as u64);
        }
        // The preroll sample comes again as the first one pulled.
        if (lib.gst.gst_element_set_state)(reader.pipeline, STATE_PLAYING) == STATE_CHANGE_FAILURE {
            return Err(reader.failure("GStreamer could not play"));
        }
    }
    Ok(Box::new(reader))
}

/// The text of `error`, freed.
///
/// # Safety
///
/// `error` is a `GError` handed over.
unsafe fn said(lib: &Libraries, error: *mut GError) -> String {
    // SAFETY: the caller's contract.
    unsafe {
        let message = (*error).message;
        let said = if message.is_null() {
            String::new()
        } else {
            CStr::from_ptr(message).to_string_lossy().into_owned()
        };
        (lib.glib.g_error_free)(error);
        said
    }
}

/// The error `bus` holds, if any, waiting up to `wait` nanoseconds; with
/// `eos`, the end of the stream too, as `Some(None)`.
fn bus_error(lib: &Libraries, bus: *mut Opaque, wait: u64, eos: bool) -> Option<Option<String>> {
    let kinds = if eos {
        MESSAGE_ERROR | MESSAGE_EOS
    } else {
        MESSAGE_ERROR
    };
    // SAFETY: a bus the caller holds; a message popped is read as GStreamer
    // lays it out, parsed as the kind it is, and freed.
    unsafe {
        let message = (lib.gst.gst_bus_timed_pop_filtered)(bus, wait, kinds);
        if message.is_null() {
            return None;
        }
        if (*message.cast::<Message>()).kind != MESSAGE_ERROR {
            (lib.gst.gst_mini_object_unref)(message);
            return Some(None);
        }
        let mut error = ptr::null_mut();
        let mut debug = ptr::null_mut();
        (lib.gst.gst_message_parse_error)(message, &mut error, &mut debug);
        if !debug.is_null() {
            (lib.glib.g_free)(debug.cast());
        }
        (lib.gst.gst_mini_object_unref)(message);
        if error.is_null() {
            return Some(None);
        }
        Some(Some(said(lib, error)))
    }
}

impl Reader {
    /// The error the pipeline's bus holds, if any.
    fn error(&self) -> Option<String> {
        bus_error(self.libraries, self.bus, 0, false).map(Option::unwrap_or_default)
    }

    /// What the pipeline's bus says went wrong, with `what`.
    fn failure(&self, what: &str) -> Error {
        Error::Format(match self.error() {
            Some(said) => format!("{what}: {said}"),
            None => what.into(),
        })
    }

    /// A sample `pull` takes from the sink, waiting a step at a time so an
    /// error ends the wait; `None` at the end of the stream.
    fn pull(
        &self,
        pull: unsafe extern "C" fn(*mut Opaque, u64) -> *mut Opaque,
    ) -> Result<Option<*mut Opaque>> {
        let lib = self.libraries;
        let mut waited = 0;
        while waited < PATIENCE {
            // SAFETY: the reader's sink.
            let sample = unsafe { pull(self.sink, STEP) };
            if !sample.is_null() {
                return Ok(Some(sample));
            }
            // SAFETY: as above.
            if unsafe { (lib.app.gst_app_sink_is_eos)(self.sink) } != 0 {
                return Ok(None);
            }
            if let Some(said) = self.error() {
                return Err(Error::Format(format!(
                    "GStreamer could not decode it: {said}"
                )));
            }
            waited += STEP;
        }
        Err(Error::Format("GStreamer took too long to decode it".into()))
    }
}

impl Decode for Reader {
    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn frames(&self) -> Option<u64> {
        self.frames
    }

    fn read(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize> {
        let lib = self.libraries;
        let channels = usize::from(self.channels);
        loop {
            let n = ((self.left.len() - self.taken) / channels).min(frames);
            if n > 0 {
                out.extend_from_slice(&self.left[self.taken..self.taken + n * channels]);
                self.taken += n * channels;
                return Ok(n);
            }
            self.left.clear();
            self.taken = 0;
            // SAFETY: the reader's sink; a sample pulled is read through
            // its mapped buffer, then unmapped and freed.
            let Some(sample) = self.pull(lib.app.gst_app_sink_try_pull_sample)? else {
                return Ok(0);
            };
            unsafe {
                let buffer = (lib.gst.gst_sample_get_buffer)(sample);
                let mut map: MapInfo = std::mem::zeroed();
                if !buffer.is_null() && (lib.gst.gst_buffer_map)(buffer, &mut map, MAP_READ) != 0 {
                    let samples = std::slice::from_raw_parts(map.data.cast::<f32>(), map.size / 4);
                    self.left.extend_from_slice(samples);
                    (lib.gst.gst_buffer_unmap)(buffer, &mut map);
                }
                (lib.gst.gst_mini_object_unref)(sample);
            }
        }
    }

    fn seek(&mut self, frame: u64) -> Result<()> {
        // To the nearest nanosecond: GStreamer lands within a frame of it,
        // as its elements round times each their own way.
        let rate = u128::from(self.sample_rate);
        let at = ((u128::from(frame) * 1_000_000_000 + rate / 2) / rate) as i64;
        // SAFETY: the reader's pipeline, playing.
        let sought = unsafe {
            (self.libraries.gst.gst_element_seek_simple)(
                self.pipeline,
                FORMAT_TIME,
                SEEK_FLAG_FLUSH | SEEK_FLAG_ACCURATE,
                at,
            )
        };
        if sought == 0 {
            return Err(self.failure("GStreamer could not seek"));
        }
        self.left.clear();
        self.taken = 0;
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let lib = self.libraries;
        // SAFETY: the pipeline is stopped, which ends its threads, before
        // the objects are released and the source they read is freed.
        unsafe {
            if !self.pipeline.is_null() {
                (lib.gst.gst_element_set_state)(self.pipeline, STATE_NULL);
            }
            for object in [self.appsrc, self.sink, self.bus, self.pipeline] {
                if !object.is_null() {
                    (lib.gst.gst_object_unref)(object);
                }
            }
            drop(Box::from_raw(self.source));
        }
    }
}

/// The AAC encoders GStreamer may have installed, best first.
const AAC_ENCODERS: [&CStr; 4] = [c"fdkaacenc", c"avenc_aac", c"voaacenc", c"faac"];
/// How long a writer waits for its file to be finished.
const FINISHING: u64 = 10_000_000_000;

/// `text` quoted for a pipeline's description.
fn quoted(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

/// AAC written into an MPEG-4 file by GStreamer.
pub(crate) struct Writer {
    libraries: &'static Libraries,
    pipeline: *mut Opaque,
    appsrc: *mut Opaque,
    bus: *mut Opaque,
    channels: u16,
    sample_rate: u32,
    /// Frames pushed, for the next buffer's time.
    pushed: u64,
}

// SAFETY: as for the reader.
unsafe impl Send for Writer {}

pub(crate) fn encoder(
    path: &std::path::Path,
    format: crate::Format,
    bitrate: u32,
) -> Result<Box<dyn crate::encode::Encode>> {
    let lib = libraries().ok_or(Error::Unsupported)?;
    // SAFETY: a factory found is released at once.
    let found = AAC_ENCODERS.iter().find(|name| unsafe {
        let factory = (lib.gst.gst_element_factory_find)(name.as_ptr());
        if !factory.is_null() {
            (lib.gst.gst_object_unref)(factory);
        }
        !factory.is_null()
    });
    let Some(name) = found else {
        return Err(Error::Unsupported);
    };
    let path = path
        .to_str()
        .ok_or_else(|| Error::File(format!("{} is not UTF-8", path.display())))?;
    let description = format!(
        "appsrc name=source format=time block=true max-bytes=1048576 \
         caps=audio/x-raw,format=F32LE,layout=interleaved,rate={rate},channels={channels} \
         ! audioconvert ! audioresample ! {encoder} bitrate={bitrate} ! mp4mux \
         ! filesink location={location}",
        rate = format.sample_rate,
        channels = format.channels.max(1),
        encoder = name.to_string_lossy(),
        location = quoted(path),
    );
    let description = std::ffi::CString::new(description)
        .map_err(|_| Error::File("the path holds a NUL".into()))?;
    let mut writer = Writer {
        libraries: lib,
        pipeline: ptr::null_mut(),
        appsrc: ptr::null_mut(),
        bus: ptr::null_mut(),
        channels: format.channels.max(1),
        sample_rate: format.sample_rate.max(1),
        pushed: 0,
    };
    // SAFETY: each object is checked before use and released by the
    // writer's drop.
    unsafe {
        let mut error = ptr::null_mut();
        writer.pipeline = (lib.gst.gst_parse_launch)(description.as_ptr(), &mut error);
        if !error.is_null() {
            let said = said(lib, error);
            if writer.pipeline.is_null() {
                return Err(Error::File(format!("GStreamer's pipeline: {said}")));
            }
        }
        if writer.pipeline.is_null() {
            return Err(Error::File("GStreamer's pipeline could not be made".into()));
        }
        writer.appsrc = (lib.gst.gst_bin_get_by_name)(writer.pipeline, c"source".as_ptr());
        writer.bus = (lib.gst.gst_element_get_bus)(writer.pipeline);
        if writer.appsrc.is_null() || writer.bus.is_null() {
            return Err(Error::File("GStreamer's pipeline is missing parts".into()));
        }
        if (lib.gst.gst_element_set_state)(writer.pipeline, STATE_PLAYING) == STATE_CHANGE_FAILURE {
            return Err(writer.failure("GStreamer could not start writing"));
        }
    }
    Ok(Box::new(writer))
}

impl Writer {
    fn failure(&self, what: &str) -> Error {
        Error::File(match bus_error(self.libraries, self.bus, 0, false) {
            Some(Some(said)) => format!("{what}: {said}"),
            _ => what.into(),
        })
    }
}

impl crate::encode::Encode for Writer {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        let lib = self.libraries;
        let frames = (samples.len() / usize::from(self.channels)) as u64;
        if frames == 0 {
            return Ok(());
        }
        let rate = u128::from(self.sample_rate);
        let time = |frames: u64| (u128::from(frames) * 1_000_000_000 / rate) as u64;
        let bytes = samples.len() * 4;
        // SAFETY: a buffer allocated here is written within its size while
        // mapped, stamped through its public fields, and handed to the
        // source, which takes it.
        unsafe {
            let buffer = (lib.gst.gst_buffer_new_allocate)(ptr::null_mut(), bytes, ptr::null_mut());
            if buffer.is_null() {
                return Err(Error::File("no GStreamer buffer".into()));
            }
            let mut map: MapInfo = std::mem::zeroed();
            if (lib.gst.gst_buffer_map)(buffer, &mut map, MAP_WRITE) == 0 {
                (lib.gst.gst_mini_object_unref)(buffer);
                return Err(Error::File(
                    "a GStreamer buffer could not be written".into(),
                ));
            }
            ptr::copy_nonoverlapping(samples.as_ptr().cast::<u8>(), map.data, bytes.min(map.size));
            (lib.gst.gst_buffer_unmap)(buffer, &mut map);
            let header = &mut *buffer.cast::<Buffer>();
            header.pts = time(self.pushed);
            header.duration = time(self.pushed + frames) - header.pts;
            if (lib.app.gst_app_src_push_buffer)(self.appsrc, buffer) != 0 {
                return Err(self.failure("GStreamer stopped writing"));
            }
        }
        self.pushed += frames;
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>> {
        let lib = self.libraries;
        // SAFETY: the writer's source; the end runs through the pipeline to
        // the file, whose bus says when it is written.
        unsafe { (lib.app.gst_app_src_end_of_stream)(self.appsrc) };
        match bus_error(lib, self.bus, FINISHING, true) {
            Some(None) => Ok(None),
            Some(Some(said)) => Err(Error::File(format!("GStreamer could not finish: {said}"))),
            None => Err(Error::File("GStreamer took too long to finish".into())),
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let lib = self.libraries;
        // SAFETY: the pipeline is stopped, which ends its threads, before
        // its objects are released.
        unsafe {
            if !self.pipeline.is_null() {
                (lib.gst.gst_element_set_state)(self.pipeline, STATE_NULL);
            }
            for object in [self.appsrc, self.bus, self.pipeline] {
                if !object.is_null() {
                    (lib.gst.gst_object_unref)(object);
                }
            }
        }
    }
}
