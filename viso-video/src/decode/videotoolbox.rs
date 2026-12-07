//! macOS and iOS: a VideoToolbox decompression session over the stream's
//! parameter sets (an AV1 stream's `av1C` record), in hardware. Each
//! packet is decoded as it is pushed, its sample holding the picture's own
//! units (parameter sets in it are the format's, and are left out, as are
//! delimiters; an AV1 temporal unit goes as it is);
//! the session hands its pixel buffer (bi-planar `420v`, or `x420` for a
//! 10-bit stream) back on its own thread into a queue, and a picture is
//! handed out locked for reading, in place, until the next is asked for.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::stream::StreamFormat;
use crate::encode::{nal, obu};
use crate::{Codec, Engine, Nv12, Packet, VideoError, YuvMatrix};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type OSStatus = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct CMSampleTimingInfo {
    duration: CMTime,
    presentation: CMTime,
    decode: CMTime,
}

#[repr(C)]
struct OutputCallbackRecord {
    callback: OutputCallback,
    refcon: *mut c_void,
}

const TIME_VALID: u32 = 1;
const TIME_INVALID: CMTime = CMTime {
    value: 0,
    timescale: 0,
    flags: 0,
    epoch: 0,
};
const NUMBER_SINT32: isize = 3;
const FORMAT_NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const FORMAT_P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");
const CODEC_H264: u32 = u32::from_be_bytes(*b"avc1");
const CODEC_HEVC: u32 = u32::from_be_bytes(*b"hvc1");
const CODEC_AV1: u32 = u32::from_be_bytes(*b"av01");
/// `kCFStringEncodingUTF8`.
const UTF8: u32 = 0x0800_0100;
/// `kCMBlockBufferAssureMemoryNowFlag`.
const ASSURE_MEMORY_NOW: u32 = 1;
/// `kVTDecodeInfo_FrameDropped`.
const FRAME_DROPPED: u32 = 1 << 1;
/// `kCVPixelBufferLock_ReadOnly`.
const LOCK_READ_ONLY: u64 = 1;

type OutputCallback =
    unsafe extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, *mut c_void, CMTime, CMTime);

/// Core Foundation's dictionary callback tables, only ever pointed at.
#[repr(C)]
struct Callbacks {
    _opaque: [u8; 0],
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeDictionaryKeyCallBacks: Callbacks;
    static kCFTypeDictionaryValueCallBacks: Callbacks;
    static kCFBooleanTrue: CFTypeRef;
    fn CFStringCreateWithCString(alloc: CFTypeRef, text: *const u8, encoding: u32) -> CFStringRef;
    fn CFDataCreate(alloc: CFTypeRef, bytes: *const u8, len: isize) -> CFTypeRef;
    fn CFRelease(cf: CFTypeRef);
    fn CFRetain(cf: CFTypeRef) -> CFTypeRef;
    fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetWidth(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetHeight(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetPixelFormatType(buffer: *mut c_void) -> u32;
    fn CVPixelBufferGetPlaneCount(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: *mut c_void, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: *mut c_void, plane: usize) -> usize;
    fn CVPixelBufferGetHeightOfPlane(buffer: *mut c_void, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms: CFStringRef;
    fn CMVideoFormatDescriptionCreate(
        alloc: CFTypeRef,
        codec: u32,
        width: i32,
        height: i32,
        extensions: CFDictionaryRef,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        alloc: CFTypeRef,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        header_length: i32,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        alloc: CFTypeRef,
        count: usize,
        sets: *const *const u8,
        sizes: *const usize,
        header_length: i32,
        extensions: CFDictionaryRef,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn CMBlockBufferCreateWithMemoryBlock(
        alloc: CFTypeRef,
        memory: *mut c_void,
        length: usize,
        block_allocator: CFTypeRef,
        custom: *const c_void,
        offset: usize,
        data_length: usize,
        flags: u32,
        out: *mut *mut c_void,
    ) -> OSStatus;
    fn CMBlockBufferReplaceDataBytes(
        source: *const c_void,
        block: *mut c_void,
        offset: usize,
        length: usize,
    ) -> OSStatus;
    fn CMSampleBufferCreateReady(
        alloc: CFTypeRef,
        data: *mut c_void,
        format: *mut c_void,
        samples: isize,
        timings: isize,
        timing: *const CMSampleTimingInfo,
        sizes: isize,
        size: *const usize,
        out: *mut *mut c_void,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTDecompressionPropertyKey_RealTime: CFStringRef;
    fn VTIsHardwareDecodeSupported(codec: u32) -> u8;
    fn VTDecompressionSessionCreate(
        alloc: CFTypeRef,
        format: *mut c_void,
        decoder_specification: CFDictionaryRef,
        image_attributes: CFDictionaryRef,
        output: *const OutputCallbackRecord,
        session: *mut *mut c_void,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    fn VTDecompressionSessionDecodeFrame(
        session: *mut c_void,
        sample: *mut c_void,
        flags: u32,
        frame_refcon: *mut c_void,
        info: *mut u32,
    ) -> OSStatus;
    fn VTDecompressionSessionInvalidate(session: *mut c_void);
}

/// A Core Foundation object this side holds a reference to.
struct Cf(CFTypeRef);

// SAFETY: Core Foundation's reference counts are atomic, and the objects
// held here (pixel buffers, a format description) are read, never shared
// for writing, across threads.
unsafe impl Send for Cf {}

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the reference is this side's and released once.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn status(what: &str, s: OSStatus) -> Result<(), VideoError> {
    if s == 0 {
        Ok(())
    } else {
        Err(VideoError::Decode(format!("{what}: OSStatus {s}")))
    }
}

/// A decoded pixel buffer and its time, retained.
struct Decoded {
    buffer: Cf,
    pts: Duration,
}

#[derive(Default)]
struct Output {
    pictures: VecDeque<Decoded>,
    error: Option<String>,
}

struct Shared {
    out: Mutex<Output>,
    ready: Condvar,
}

/// The picture handed out: its buffer, locked for reading.
struct Held(Cf);

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the buffer was locked read-only when it was held.
        unsafe { CVPixelBufferUnlockBaseAddress(self.0.0.cast_mut(), LOCK_READ_ONLY) };
    }
}

pub(crate) struct Stream {
    session: *mut c_void,
    codec: Codec,
    format: Cf,
    shared: Arc<Shared>,
    /// The reference the session's callback holds, given back on drop.
    refcon: *const Shared,
    matrix: YuvMatrix,
    transfer: viso_media::Transfer,
    held: Option<Held>,
}

// SAFETY: a decompression session may be driven from any thread, one call
// at a time, which `&mut self` ensures; the callback's state is behind a
// mutex.
unsafe impl Send for Stream {}

unsafe extern "C" fn decoded(
    refcon: *mut c_void,
    _frame: *mut c_void,
    status: OSStatus,
    info: u32,
    image: *mut c_void,
    pts: CMTime,
    _duration: CMTime,
) {
    // SAFETY: `refcon` is the `Shared` the stream keeps a reference to for
    // the session's life.
    let shared = unsafe { &*refcon.cast::<Shared>() };
    let mut out = shared.out.lock().unwrap_or_else(|e| e.into_inner());
    if status != 0 {
        out.error = Some(format!("the decoder failed: OSStatus {status}"));
    } else if info & FRAME_DROPPED == 0 && !image.is_null() {
        let at = if pts.flags & TIME_VALID != 0 && pts.timescale > 0 {
            Duration::from_nanos(
                (i128::from(pts.value) * 1_000_000_000 / i128::from(pts.timescale)).max(0) as u64,
            )
        } else {
            Duration::ZERO
        };
        // SAFETY: the session's buffer, retained to outlive the callback.
        let buffer = Cf(unsafe { CFRetain(image) });
        out.pictures.push_back(Decoded { buffer, pts: at });
    }
    drop(out);
    shared.ready.notify_all();
}

/// Where this device decodes `codec`'s streams: in hardware where
/// VideoToolbox says so, H.264 and HEVC in software otherwise; AV1 only in
/// hardware.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    let kind = match codec {
        Codec::H264 => CODEC_H264,
        Codec::Hevc => CODEC_HEVC,
        Codec::Av1 => CODEC_AV1,
        _ => return None,
    };
    // SAFETY: a query of the codec type, no pointers.
    if unsafe { VTIsHardwareDecodeSupported(kind) } != 0 {
        Some(Engine::Hardware)
    } else {
        (codec != Codec::Av1).then_some(Engine::Software)
    }
}

/// The format description of an AV1 stream: its size and its `av1C`
/// record among the sample description's atoms.
fn av1_format(f: &StreamFormat) -> Result<Cf, VideoError> {
    let record = obu::av1_config(&f.sets.sps)
        .ok_or_else(|| VideoError::Decode("a sequence header that does not parse".into()))?;
    // SAFETY: the CF objects made here live to the end of the function; the
    // description retains what it keeps.
    unsafe {
        let data = Cf(CFDataCreate(
            ptr::null(),
            record.as_ptr(),
            record.len() as isize,
        ));
        let name = Cf(CFStringCreateWithCString(
            ptr::null(),
            c"av1C".as_ptr().cast(),
            UTF8,
        ));
        let dictionary = |keys: &[CFTypeRef], values: &[CFTypeRef]| {
            Cf(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ))
        };
        let atoms = dictionary(&[name.0], &[data.0]);
        let extensions = dictionary(
            &[kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms],
            &[atoms.0],
        );
        let mut format = ptr::null_mut();
        let s = CMVideoFormatDescriptionCreate(
            ptr::null(),
            CODEC_AV1,
            f.width as i32,
            f.height as i32,
            extensions.0,
            &mut format,
        );
        if s != 0 || format.is_null() {
            return Err(VideoError::Decode(format!(
                "the sequence header: OSStatus {s}"
            )));
        }
        Ok(Cf(format))
    }
}

/// The format description of an H.264 or HEVC stream, from its parameter
/// sets.
fn nal_format(f: &StreamFormat) -> Result<Cf, VideoError> {
    let sets = &f.sets;
    let units: Vec<&[u8]> = sets
        .vps
        .iter()
        .map(Vec::as_slice)
        .chain([sets.sps.as_slice(), sets.pps.as_slice()])
        .collect();
    let pointers: Vec<*const u8> = units.iter().map(|u| u.as_ptr()).collect();
    let sizes: Vec<usize> = units.iter().map(|u| u.len()).collect();
    let mut format = ptr::null_mut();
    // SAFETY: `units.len()` parameter sets, each a pointer and a size,
    // read into a new format description.
    let s = unsafe {
        match f.codec {
            Codec::Hevc => CMVideoFormatDescriptionCreateFromHEVCParameterSets(
                ptr::null(),
                units.len(),
                pointers.as_ptr(),
                sizes.as_ptr(),
                4,
                ptr::null(),
                &mut format,
            ),
            _ => CMVideoFormatDescriptionCreateFromH264ParameterSets(
                ptr::null(),
                units.len(),
                pointers.as_ptr(),
                sizes.as_ptr(),
                4,
                &mut format,
            ),
        }
    };
    if s != 0 || format.is_null() {
        return Err(VideoError::Decode(format!(
            "the parameter sets: OSStatus {s}"
        )));
    }
    Ok(Cf(format))
}

impl Stream {
    pub(crate) fn new(f: &StreamFormat) -> Result<Stream, VideoError> {
        let format = match f.codec {
            Codec::Av1 => av1_format(f)?,
            _ => nal_format(f)?,
        };
        let pixel = if f.wide() {
            FORMAT_P010_VIDEO
        } else {
            FORMAT_NV12_VIDEO
        };
        let shared = Arc::new(Shared {
            out: Mutex::new(Output::default()),
            ready: Condvar::new(),
        });
        let refcon = Arc::into_raw(shared.clone());
        // SAFETY: the attributes are CF objects alive across the call; the
        // callback's reference is given back if the session is not made.
        unsafe {
            let number = Cf(CFNumberCreate(
                ptr::null(),
                NUMBER_SINT32,
                (&raw const pixel).cast(),
            ));
            let empty = Cf(CFDictionaryCreate(
                ptr::null(),
                ptr::null(),
                ptr::null(),
                0,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ));
            let keys = [
                kCVPixelBufferPixelFormatTypeKey,
                kCVPixelBufferIOSurfacePropertiesKey,
            ];
            let values = [number.0, empty.0];
            let attributes = Cf(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                2,
                (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
                (&raw const kCFTypeDictionaryValueCallBacks).cast(),
            ));
            let record = OutputCallbackRecord {
                callback: decoded,
                refcon: refcon.cast_mut().cast(),
            };
            let mut session = ptr::null_mut();
            let s = VTDecompressionSessionCreate(
                ptr::null(),
                format.0.cast_mut(),
                ptr::null(),
                attributes.0,
                &record,
                &mut session,
            );
            if s != 0 || session.is_null() {
                drop(Arc::from_raw(refcon));
                return Err(VideoError::Unsupported);
            }
            VTSessionSetProperty(
                session,
                kVTDecompressionPropertyKey_RealTime,
                kCFBooleanTrue,
            );
            Ok(Stream {
                session,
                codec: f.codec,
                format,
                shared,
                refcon,
                matrix: if f.wide() {
                    YuvMatrix::Bt2020
                } else {
                    YuvMatrix::Bt709
                },
                transfer: f.transfer,
                held: None,
            })
        }
    }

    pub(crate) fn push(&mut self, packet: &Packet) -> Result<(), VideoError> {
        let codec = self.codec;
        let left_out = |u: &[u8]| nal::is_parameter_set(codec, u) || nal::is_delimiter(codec, u);
        let picture;
        let data = if codec == Codec::Av1 {
            &packet.data
        } else if packet.units().any(left_out) {
            picture = nal::length_prefixed(packet.units().filter(|u| !left_out(u)));
            &picture
        } else {
            &packet.data
        };
        if data.is_empty() {
            return Ok(());
        }
        let pts = CMTime {
            value: packet.pts.as_nanos() as i64,
            timescale: 1_000_000_000,
            flags: TIME_VALID,
            epoch: 0,
        };
        // SAFETY: a block buffer of its own memory takes a copy of the
        // packet; the sample over it is decoded at once, then released.
        unsafe {
            let mut block = ptr::null_mut();
            status(
                "a block buffer",
                CMBlockBufferCreateWithMemoryBlock(
                    ptr::null(),
                    ptr::null_mut(),
                    data.len(),
                    ptr::null(),
                    ptr::null(),
                    0,
                    data.len(),
                    ASSURE_MEMORY_NOW,
                    &mut block,
                ),
            )?;
            let block = Cf(block);
            status(
                "the packet's copy",
                CMBlockBufferReplaceDataBytes(
                    data.as_ptr().cast(),
                    block.0.cast_mut(),
                    0,
                    data.len(),
                ),
            )?;
            let timing = CMSampleTimingInfo {
                duration: TIME_INVALID,
                presentation: pts,
                decode: TIME_INVALID,
            };
            let size = data.len();
            let mut sample = ptr::null_mut();
            status(
                "a sample",
                CMSampleBufferCreateReady(
                    ptr::null(),
                    block.0.cast_mut(),
                    self.format.0.cast_mut(),
                    1,
                    1,
                    &timing,
                    1,
                    &size,
                    &mut sample,
                ),
            )?;
            let sample = Cf(sample);
            // Synchronously: the picture is out when the call returns.
            let mut info = 0;
            status(
                "decoding",
                VTDecompressionSessionDecodeFrame(
                    self.session,
                    sample.0.cast_mut(),
                    0,
                    ptr::null_mut(),
                    &mut info,
                ),
            )?;
        }
        Ok(())
    }

    pub(crate) fn advance(&mut self, deadline: Instant) -> Result<Option<Duration>, VideoError> {
        self.held = None;
        let mut out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(why) = out.error.take() {
                return Err(VideoError::Decode(why));
            }
            if let Some(d) = out.pictures.pop_front() {
                drop(out);
                // SAFETY: the retained buffer, locked read-only until the
                // held picture is let go.
                if unsafe { CVPixelBufferLockBaseAddress(d.buffer.0.cast_mut(), LOCK_READ_ONLY) }
                    != 0
                {
                    return Err(VideoError::Decode("a picture could not be locked".into()));
                }
                self.held = Some(Held(d.buffer));
                return Ok(Some(d.pts));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            out = self
                .shared
                .ready
                .wait_timeout(out, deadline - now)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        let buffer = self.held.as_ref()?.0.0.cast_mut();
        // SAFETY: the held buffer is locked; its planes are read where they
        // lie, `rows` rows `stride` bytes apart.
        unsafe {
            let format = CVPixelBufferGetPixelFormatType(buffer);
            let wide = format == FORMAT_P010_VIDEO;
            if !(wide || format == FORMAT_NV12_VIDEO) || CVPixelBufferGetPlaneCount(buffer) != 2 {
                return None;
            }
            let plane = |i: usize| -> Option<(&[u8], usize)> {
                let base = CVPixelBufferGetBaseAddressOfPlane(buffer, i);
                if base.is_null() {
                    return None;
                }
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, i);
                let rows = CVPixelBufferGetHeightOfPlane(buffer, i);
                Some((std::slice::from_raw_parts(base, stride * rows), stride))
            };
            let (y, y_stride) = plane(0)?;
            let (uv, uv_stride) = plane(1)?;
            Some(Nv12 {
                width: CVPixelBufferGetWidth(buffer) as u32,
                height: CVPixelBufferGetHeight(buffer) as u32,
                y,
                y_stride,
                uv,
                uv_stride,
                matrix: self.matrix,
                full_range: false,
                left_chroma: true,
                wide,
                transfer: self.transfer,
            })
        }
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.held = None;
        // SAFETY: the session is invalidated (no callback after) and
        // released, then the callback's reference given back, each once.
        unsafe {
            VTDecompressionSessionInvalidate(self.session);
            CFRelease(self.session);
            drop(Arc::from_raw(self.refcon));
        }
    }
}
