//! macOS and iOS: a VideoToolbox compression session, in hardware where the
//! machine has the codec. Pictures are copied into pixel buffers from the
//! session's own pool (so the encoder reads them where they lie, in an
//! IOSurface), coded in the order pushed, and handed back on VideoToolbox's
//! thread into a queue the encoder drains.

use std::collections::VecDeque;
use std::ffi::{c_char, c_void};
use std::ptr;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use viso_media::Transfer;

use super::nal::{self, ParameterSets};
use super::{EncoderConfig, H264Profile, Packet, Picture};
use crate::{Codec, Engine, VideoError};

type CFTypeRef = *const c_void;
type CFStringRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFArrayRef = *const c_void;
type OSStatus = i32;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

const TIME_VALID: u32 = 1;
const TIME_INVALID: CMTime = CMTime {
    value: 0,
    timescale: 0,
    flags: 0,
    epoch: 0,
};

fn cm_time(t: Duration) -> CMTime {
    CMTime {
        value: t.as_nanos() as i64,
        timescale: 1_000_000_000,
        flags: TIME_VALID,
        epoch: 0,
    }
}

const NUMBER_SINT32: isize = 3;
const NUMBER_FLOAT64: isize = 6;

const CODEC_H264: u32 = u32::from_be_bytes(*b"avc1");
const CODEC_HEVC: u32 = u32::from_be_bytes(*b"hvc1");
const FORMAT_NV12_VIDEO: u32 = u32::from_be_bytes(*b"420v");
const FORMAT_NV12_FULL: u32 = u32::from_be_bytes(*b"420f");
const FORMAT_P010_VIDEO: u32 = u32::from_be_bytes(*b"x420");
const FORMAT_P010_FULL: u32 = u32::from_be_bytes(*b"xf20");
const FORMAT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");

/// `kVTEncodeInfo_FrameDropped`.
const FRAME_DROPPED: u32 = 1 << 1;

/// Core Foundation's dictionary callback tables, only ever pointed at.
#[repr(C)]
struct Callbacks {
    _opaque: [u8; 0],
}

type OutputCallback = unsafe extern "C" fn(*mut c_void, *mut c_void, OSStatus, u32, *mut c_void);

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFBooleanFalse: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: Callbacks;
    static kCFTypeDictionaryValueCallBacks: Callbacks;
    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(alloc: CFTypeRef, kind: isize, value: *const c_void) -> CFTypeRef;
    fn CFDictionaryCreate(
        alloc: CFTypeRef,
        keys: *const CFTypeRef,
        values: *const CFTypeRef,
        count: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
    fn CFDictionaryGetValue(dict: CFDictionaryRef, key: CFTypeRef) -> CFTypeRef;
    fn CFArrayGetCount(array: CFArrayRef) -> isize;
    fn CFArrayGetValueAtIndex(array: CFArrayRef, index: isize) -> CFTypeRef;
    fn CFBooleanGetValue(b: CFTypeRef) -> u8;
    #[cfg(target_os = "macos")]
    fn CFNumberGetValue(number: CFTypeRef, kind: isize, value: *mut c_void) -> u8;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;
    static kCVPixelBufferWidthKey: CFStringRef;
    static kCVPixelBufferHeightKey: CFStringRef;
    static kCVPixelBufferIOSurfacePropertiesKey: CFStringRef;
    static kCVImageBufferColorPrimaries_ITU_R_709_2: CFStringRef;
    static kCVImageBufferColorPrimaries_ITU_R_2020: CFStringRef;
    static kCVImageBufferTransferFunction_ITU_R_709_2: CFStringRef;
    static kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ: CFStringRef;
    static kCVImageBufferTransferFunction_ITU_R_2100_HLG: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_709_2: CFStringRef;
    static kCVImageBufferYCbCrMatrix_ITU_R_2020: CFStringRef;
    fn CVPixelBufferPoolCreatePixelBuffer(
        alloc: CFTypeRef,
        pool: *mut c_void,
        out: *mut *mut c_void,
    ) -> i32;
    fn CVPixelBufferLockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferUnlockBaseAddress(buffer: *mut c_void, flags: u64) -> i32;
    fn CVPixelBufferGetBaseAddress(buffer: *mut c_void) -> *mut u8;
    fn CVPixelBufferGetBytesPerRow(buffer: *mut c_void) -> usize;
    fn CVPixelBufferGetBaseAddressOfPlane(buffer: *mut c_void, plane: usize) -> *mut u8;
    fn CVPixelBufferGetBytesPerRowOfPlane(buffer: *mut c_void, plane: usize) -> usize;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    static kCMSampleAttachmentKey_NotSync: CFStringRef;
    fn CMSampleBufferGetDataBuffer(sample: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetFormatDescription(sample: *mut c_void) -> *mut c_void;
    fn CMSampleBufferGetPresentationTimeStamp(sample: *mut c_void) -> CMTime;
    fn CMSampleBufferGetSampleAttachmentsArray(sample: *mut c_void, create: u8) -> CFArrayRef;
    fn CMBlockBufferGetDataLength(block: *mut c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(
        block: *mut c_void,
        offset: usize,
        length: usize,
        dest: *mut c_void,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        desc: *mut c_void,
        index: usize,
        set: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        header_length: *mut i32,
    ) -> OSStatus;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        desc: *mut c_void,
        index: usize,
        set: *mut *const u8,
        size: *mut usize,
        count: *mut usize,
        header_length: *mut i32,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTCompressionPropertyKey_RealTime: CFStringRef;
    static kVTCompressionPropertyKey_AverageBitRate: CFStringRef;
    static kVTCompressionPropertyKey_MaxKeyFrameInterval: CFStringRef;
    static kVTCompressionPropertyKey_AllowFrameReordering: CFStringRef;
    static kVTCompressionPropertyKey_ProfileLevel: CFStringRef;
    static kVTCompressionPropertyKey_ExpectedFrameRate: CFStringRef;
    static kVTCompressionPropertyKey_ColorPrimaries: CFStringRef;
    static kVTCompressionPropertyKey_TransferFunction: CFStringRef;
    static kVTCompressionPropertyKey_YCbCrMatrix: CFStringRef;
    static kVTEncodeFrameOptionKey_ForceKeyFrame: CFStringRef;
    // Only macOS chooses: iOS always codes in hardware.
    #[cfg(target_os = "macos")]
    static kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: CFStringRef;
    static kVTVideoEncoderSpecification_EnableLowLatencyRateControl: CFStringRef;
    static kVTProfileLevel_H264_Baseline_AutoLevel: CFStringRef;
    static kVTProfileLevel_H264_Main_AutoLevel: CFStringRef;
    static kVTProfileLevel_H264_High_AutoLevel: CFStringRef;
    static kVTProfileLevel_HEVC_Main_AutoLevel: CFStringRef;
    static kVTProfileLevel_HEVC_Main10_AutoLevel: CFStringRef;
    fn VTCompressionSessionCreate(
        alloc: CFTypeRef,
        width: i32,
        height: i32,
        codec: u32,
        encoder_specification: CFDictionaryRef,
        source_attributes: CFDictionaryRef,
        compressed_allocator: CFTypeRef,
        output: OutputCallback,
        refcon: *mut c_void,
        session: *mut *mut c_void,
    ) -> OSStatus;
    fn VTSessionSetProperty(session: *mut c_void, key: CFStringRef, value: CFTypeRef) -> OSStatus;
    fn VTCompressionSessionPrepareToEncodeFrames(session: *mut c_void) -> OSStatus;
    fn VTCompressionSessionGetPixelBufferPool(session: *mut c_void) -> *mut c_void;
    fn VTCompressionSessionEncodeFrame(
        session: *mut c_void,
        image: *mut c_void,
        pts: CMTime,
        duration: CMTime,
        properties: CFDictionaryRef,
        frame_refcon: *mut c_void,
        info: *mut u32,
    ) -> OSStatus;
    fn VTCompressionSessionCompleteFrames(session: *mut c_void, until: CMTime) -> OSStatus;
    fn VTCompressionSessionInvalidate(session: *mut c_void);
    #[cfg(target_os = "macos")]
    static kVTVideoEncoderList_CodecType: CFStringRef;
    #[cfg(target_os = "macos")]
    static kVTVideoEncoderList_IsHardwareAccelerated: CFStringRef;
    #[cfg(target_os = "macos")]
    fn VTCopyVideoEncoderList(options: CFDictionaryRef, list: *mut CFArrayRef) -> OSStatus;
}

/// Where this device codes `codec`'s streams: on macOS as VideoToolbox
/// lists its encoders, a hardware one taken over a software one; iOS codes
/// H.264 and HEVC in hardware. VideoToolbox codes no AV1.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    let kind = match codec {
        Codec::H264 => CODEC_H264,
        Codec::Hevc => CODEC_HEVC,
        _ => return None,
    };
    #[cfg(not(target_os = "macos"))]
    {
        let _ = kind;
        Some(Engine::Hardware)
    }
    #[cfg(target_os = "macos")]
    // SAFETY: the list is VideoToolbox's copy, released by `Cf`; its
    // entries and their values are read while it is held.
    unsafe {
        let mut list: CFArrayRef = ptr::null();
        if VTCopyVideoEncoderList(ptr::null(), &mut list) != 0 || list.is_null() {
            return None;
        }
        let list = Cf(list);
        let mut found = None;
        for i in 0..CFArrayGetCount(list.0) {
            let entry = CFArrayGetValueAtIndex(list.0, i);
            let named = CFDictionaryGetValue(entry, kVTVideoEncoderList_CodecType);
            let mut value = 0i32;
            if named.is_null()
                || CFNumberGetValue(named, NUMBER_SINT32, (&raw mut value).cast()) == 0
                || value as u32 != kind
            {
                continue;
            }
            let hardware = CFDictionaryGetValue(entry, kVTVideoEncoderList_IsHardwareAccelerated);
            if !hardware.is_null() && CFBooleanGetValue(hardware) != 0 {
                return Some(Engine::Hardware);
            }
            found = Some(Engine::Software);
        }
        found
    }
}

unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// `kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel`, looked up as the
/// program runs (VideoToolbox has it from macOS 12 and iOS 15); before
/// then, Baseline, which VideoToolbox codes with the constrained tools only.
fn constrained_baseline() -> CFStringRef {
    // `RTLD_DEFAULT`: every image loaded.
    let everywhere = ptr::without_provenance_mut::<c_void>(usize::MAX - 1);
    // SAFETY: a lookup of a data symbol by its NUL-terminated name; where
    // found, it is the framework's `CFStringRef` constant, and the
    // framework stays loaded.
    unsafe {
        let found = dlsym(
            everywhere,
            c"kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel".as_ptr(),
        );
        if found.is_null() {
            kVTProfileLevel_H264_Baseline_AutoLevel
        } else {
            *found.cast::<CFStringRef>()
        }
    }
}

/// A Core Foundation object this side holds a reference to.
struct Cf(CFTypeRef);

impl Drop for Cf {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: the reference was made by a Create call and is
            // released once.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn number_i32(v: i32) -> Cf {
    // SAFETY: `v` is read as the 32-bit integer the kind names.
    Cf(unsafe { CFNumberCreate(ptr::null(), NUMBER_SINT32, (&raw const v).cast()) })
}

fn number_f64(v: f64) -> Cf {
    // SAFETY: as above, for a double.
    Cf(unsafe { CFNumberCreate(ptr::null(), NUMBER_FLOAT64, (&raw const v).cast()) })
}

fn dictionary(pairs: &[(CFStringRef, CFTypeRef)]) -> Cf {
    let keys: Vec<CFTypeRef> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<CFTypeRef> = pairs.iter().map(|p| p.1).collect();
    // SAFETY: the two arrays hold `pairs.len()` live CF objects each; the
    // callbacks retain them into the dictionary.
    Cf(unsafe {
        CFDictionaryCreate(
            ptr::null(),
            keys.as_ptr(),
            values.as_ptr(),
            pairs.len() as isize,
            (&raw const kCFTypeDictionaryKeyCallBacks).cast(),
            (&raw const kCFTypeDictionaryValueCallBacks).cast(),
        )
    })
}

fn status(what: &str, s: OSStatus) -> Result<(), VideoError> {
    if s == 0 {
        Ok(())
    } else {
        Err(VideoError::Encode(format!("{what}: OSStatus {s}")))
    }
}

/// What VideoToolbox's thread hands back.
#[derive(Default)]
struct Output {
    packets: VecDeque<Packet>,
    sets: Option<ParameterSets>,
    error: Option<String>,
}

struct Shared {
    codec: Codec,
    out: Mutex<Output>,
    /// Told when a packet or an error comes.
    ready: Condvar,
}

pub struct Encoder {
    config: EncoderConfig,
    /// The session, made at the first picture, whose layout it takes.
    session: *mut c_void,
    format: u32,
    shared: Arc<Shared>,
    /// The reference the session's callback holds, given back on drop.
    refcon: *const Shared,
}

// SAFETY: a compression session may be driven from any thread, one call at
// a time, which `&mut self` ensures; the callback's state is behind a mutex.
unsafe impl Send for Encoder {}

/// The callback VideoToolbox calls with each coded picture.
unsafe extern "C" fn output(
    refcon: *mut c_void,
    _frame: *mut c_void,
    status: OSStatus,
    flags: u32,
    sample: *mut c_void,
) {
    // SAFETY: `refcon` is the `Shared` the encoder keeps alive until the
    // session is invalidated.
    let shared = unsafe { &*refcon.cast::<Shared>() };
    let mut out = shared.out.lock().unwrap_or_else(|e| e.into_inner());
    if status != 0 {
        out.error
            .get_or_insert(format!("encode: OSStatus {status}"));
        shared.ready.notify_all();
        return;
    }
    if sample.is_null() || flags & FRAME_DROPPED != 0 {
        return;
    }
    // SAFETY: `sample` is the live sample buffer of this call.
    let packet = unsafe { packet(shared.codec, sample, &mut out.sets) };
    match packet {
        Ok(p) => out.packets.push_back(p),
        Err(e) => {
            out.error.get_or_insert(e);
        }
    }
    shared.ready.notify_all();
}

/// The coded picture of `sample`, and the stream's parameter sets from its
/// format the first time.
///
/// # Safety
///
/// `sample` is a live `CMSampleBuffer`.
unsafe fn packet(
    codec: Codec,
    sample: *mut c_void,
    sets: &mut Option<ParameterSets>,
) -> Result<Packet, String> {
    // SAFETY: getters on the live sample buffer; the block buffer is its
    // own, copied out before the call returns.
    unsafe {
        if sets.is_none() {
            *sets = format_sets(codec, CMSampleBufferGetFormatDescription(sample));
        }
        let block = CMSampleBufferGetDataBuffer(sample);
        if block.is_null() {
            return Err("a coded picture without data".into());
        }
        let len = CMBlockBufferGetDataLength(block);
        let mut data = vec![0u8; len];
        let s = CMBlockBufferCopyDataBytes(block, 0, len, data.as_mut_ptr().cast());
        if s != 0 {
            return Err(format!("copy: OSStatus {s}"));
        }
        let t = CMSampleBufferGetPresentationTimeStamp(sample);
        let pts = if t.flags & TIME_VALID != 0 && t.timescale > 0 {
            Duration::from_nanos(
                (i128::from(t.value) * 1_000_000_000 / i128::from(t.timescale)).max(0) as u64,
            )
        } else {
            Duration::ZERO
        };
        let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, 0);
        let keyframe = if attachments.is_null() || CFArrayGetCount(attachments) == 0 {
            true
        } else {
            let first = CFArrayGetValueAtIndex(attachments, 0);
            let not_sync = CFDictionaryGetValue(first, kCMSampleAttachmentKey_NotSync);
            not_sync.is_null() || CFBooleanGetValue(not_sync) == 0
        };
        Ok(Packet {
            data,
            pts,
            keyframe,
        })
    }
}

/// The parameter sets a coded stream's format description holds.
///
/// # Safety
///
/// `desc` is null or a live video format description.
unsafe fn format_sets(codec: Codec, desc: *mut c_void) -> Option<ParameterSets> {
    if desc.is_null() {
        return None;
    }
    type GetSet = unsafe extern "C" fn(
        *mut c_void,
        usize,
        *mut *const u8,
        *mut usize,
        *mut usize,
        *mut i32,
    ) -> OSStatus;
    let get: GetSet = match codec {
        Codec::Hevc => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex,
        _ => CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
    };
    let mut units: Vec<&[u8]> = Vec::new();
    let mut count = 0usize;
    let mut index = 0usize;
    loop {
        let (mut set, mut size) = (ptr::null::<u8>(), 0usize);
        // SAFETY: the out-pointers are live; the set's bytes belong to the
        // description, which outlives this function.
        let s = unsafe {
            get(
                desc,
                index,
                &mut set,
                &mut size,
                &mut count,
                ptr::null_mut(),
            )
        };
        if s != 0 || set.is_null() {
            break;
        }
        // SAFETY: VideoToolbox gives `size` readable bytes at `set`.
        units.push(unsafe { std::slice::from_raw_parts(set, size) });
        index += 1;
        if index >= count {
            break;
        }
    }
    nal::parameter_sets(codec, units)
}

impl Encoder {
    pub fn new(config: &EncoderConfig) -> Result<Encoder, VideoError> {
        if config.codec == Codec::Av1 {
            return Err(VideoError::Unsupported);
        }
        let shared = Arc::new(Shared {
            codec: config.codec,
            out: Mutex::new(Output::default()),
            ready: Condvar::new(),
        });
        Ok(Encoder {
            config: *config,
            session: ptr::null_mut(),
            format: 0,
            refcon: ptr::null(),
            shared,
        })
    }

    fn pixel_format(picture: &Picture<'_>) -> u32 {
        match picture {
            Picture::Nv12(p) => match (p.wide, p.full_range) {
                (false, false) => FORMAT_NV12_VIDEO,
                (false, true) => FORMAT_NV12_FULL,
                (true, false) => FORMAT_P010_VIDEO,
                (true, true) => FORMAT_P010_FULL,
            },
            Picture::Bgra { .. } => FORMAT_BGRA,
        }
    }

    /// Opens the session for pictures of `format`.
    fn open(&mut self, format: u32) -> Result<(), VideoError> {
        let c = self.config;
        // SAFETY: the statics are VideoToolbox's, CoreVideo's and Core
        // Foundation's constant objects; the dictionaries made here live to
        // the end of the function, and the session retains what it keeps.
        unsafe {
            let (w, h) = (number_i32(c.width as i32), number_i32(c.height as i32));
            let pixel = number_i32(format as i32);
            let surface = dictionary(&[]);
            let source = dictionary(&[
                (kCVPixelBufferPixelFormatTypeKey, pixel.0),
                (kCVPixelBufferWidthKey, w.0),
                (kCVPixelBufferHeightKey, h.0),
                (kCVPixelBufferIOSurfacePropertiesKey, surface.0),
            ]);
            let mut spec: Vec<(CFStringRef, CFTypeRef)> = Vec::new();
            #[cfg(target_os = "macos")]
            spec.push((
                kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder,
                kCFBooleanTrue,
            ));
            if c.realtime {
                spec.push((
                    kVTVideoEncoderSpecification_EnableLowLatencyRateControl,
                    kCFBooleanTrue,
                ));
            }
            let codec = if c.codec == Codec::Hevc {
                CODEC_HEVC
            } else {
                CODEC_H264
            };
            let refcon = Arc::into_raw(self.shared.clone());
            let mut session = ptr::null_mut();
            let mut s = 1;
            // Low-latency control first where asked, then without it.
            for n in (0..=spec.len()).rev() {
                let spec = dictionary(&spec[..n]);
                s = VTCompressionSessionCreate(
                    ptr::null(),
                    c.width as i32,
                    c.height as i32,
                    codec,
                    spec.0,
                    source.0,
                    ptr::null(),
                    output,
                    refcon.cast_mut().cast(),
                    &mut session,
                );
                if s == 0 {
                    break;
                }
            }
            if s != 0 || session.is_null() {
                drop(Arc::from_raw(refcon));
                return Err(if s == -12908 {
                    // kVTCouldNotFindVideoEncoderErr
                    VideoError::Unsupported
                } else {
                    VideoError::Encode(format!("session: OSStatus {s}"))
                });
            }
            self.session = session;
            self.refcon = refcon;
            self.format = format;
            let set =
                |key: CFStringRef, value: CFTypeRef| VTSessionSetProperty(session, key, value);
            set(
                kVTCompressionPropertyKey_RealTime,
                if c.realtime {
                    kCFBooleanTrue
                } else {
                    kCFBooleanFalse
                },
            );
            set(
                kVTCompressionPropertyKey_AllowFrameReordering,
                kCFBooleanFalse,
            );
            let profile = match (c.codec, c.depth(), c.profile) {
                (Codec::Hevc, 10, _) => kVTProfileLevel_HEVC_Main10_AutoLevel,
                (Codec::Hevc, _, _) => kVTProfileLevel_HEVC_Main_AutoLevel,
                (_, _, H264Profile::ConstrainedBaseline) => constrained_baseline(),
                (_, _, H264Profile::Main) => kVTProfileLevel_H264_Main_AutoLevel,
                (_, _, H264Profile::High) => kVTProfileLevel_H264_High_AutoLevel,
            };
            status(
                "profile",
                set(kVTCompressionPropertyKey_ProfileLevel, profile),
            )?;
            let rate = number_i32(c.bitrate.min(i32::MAX as u32) as i32);
            status(
                "bitrate",
                set(kVTCompressionPropertyKey_AverageBitRate, rate.0),
            )?;
            let gop = number_i32(c.keyframe_interval as i32);
            set(kVTCompressionPropertyKey_MaxKeyFrameInterval, gop.0);
            let fps = number_f64(c.frame_rate);
            set(kVTCompressionPropertyKey_ExpectedFrameRate, fps.0);
            let (primaries, transfer, matrix) = match c.transfer {
                Transfer::Sdr => (
                    kCVImageBufferColorPrimaries_ITU_R_709_2,
                    kCVImageBufferTransferFunction_ITU_R_709_2,
                    kCVImageBufferYCbCrMatrix_ITU_R_709_2,
                ),
                Transfer::Pq => (
                    kCVImageBufferColorPrimaries_ITU_R_2020,
                    kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ,
                    kCVImageBufferYCbCrMatrix_ITU_R_2020,
                ),
                Transfer::Hlg => (
                    kCVImageBufferColorPrimaries_ITU_R_2020,
                    kCVImageBufferTransferFunction_ITU_R_2100_HLG,
                    kCVImageBufferYCbCrMatrix_ITU_R_2020,
                ),
            };
            set(kVTCompressionPropertyKey_ColorPrimaries, primaries);
            set(kVTCompressionPropertyKey_TransferFunction, transfer);
            set(kVTCompressionPropertyKey_YCbCrMatrix, matrix);
            status(
                "prepare",
                VTCompressionSessionPrepareToEncodeFrames(session),
            )?;
        }
        Ok(())
    }

    pub fn push(
        &mut self,
        picture: Picture<'_>,
        pts: Duration,
        key: bool,
    ) -> Result<(), VideoError> {
        self.check()?;
        let format = Self::pixel_format(&picture);
        if self.session.is_null() {
            self.open(format)?;
        } else if format != self.format {
            return Err(VideoError::Encode(
                "a picture of another layout than the first".into(),
            ));
        }
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        // SAFETY: the pool is the open session's; the pixel buffer is locked
        // while its planes are written, each row within its plane's stride
        // and height, then handed to the session, which retains it.
        unsafe {
            let pool = VTCompressionSessionGetPixelBufferPool(self.session);
            if pool.is_null() {
                return Err(VideoError::Encode(
                    "the session has no pixel buffer pool".into(),
                ));
            }
            let mut buffer = ptr::null_mut();
            let s = CVPixelBufferPoolCreatePixelBuffer(ptr::null(), pool, &mut buffer);
            if s != 0 || buffer.is_null() {
                return Err(VideoError::Encode(format!("pixel buffer: CVReturn {s}")));
            }
            let buffer = Cf(buffer);
            let pb = buffer.0.cast_mut();
            CVPixelBufferLockBaseAddress(pb, 0);
            let copy = |dst: *mut u8,
                        dst_stride: usize,
                        src: &[u8],
                        src_stride: usize,
                        rows: usize,
                        row: usize| {
                for r in 0..rows {
                    ptr::copy_nonoverlapping(
                        src.as_ptr().add(r * src_stride),
                        dst.add(r * dst_stride),
                        row,
                    );
                }
            };
            match picture {
                Picture::Nv12(p) => {
                    let row = w * if p.wide { 2 } else { 1 };
                    copy(
                        CVPixelBufferGetBaseAddressOfPlane(pb, 0),
                        CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
                        p.y,
                        p.y_stride,
                        h,
                        row,
                    );
                    copy(
                        CVPixelBufferGetBaseAddressOfPlane(pb, 1),
                        CVPixelBufferGetBytesPerRowOfPlane(pb, 1),
                        p.uv,
                        p.uv_stride,
                        h / 2,
                        row,
                    );
                }
                Picture::Bgra { data, stride } => copy(
                    CVPixelBufferGetBaseAddress(pb),
                    CVPixelBufferGetBytesPerRow(pb),
                    data,
                    stride,
                    h,
                    w * 4,
                ),
            }
            CVPixelBufferUnlockBaseAddress(pb, 0);
            let force =
                key.then(|| dictionary(&[(kVTEncodeFrameOptionKey_ForceKeyFrame, kCFBooleanTrue)]));
            let s = VTCompressionSessionEncodeFrame(
                self.session,
                pb,
                cm_time(pts),
                TIME_INVALID,
                force.as_ref().map_or(ptr::null(), |d| d.0),
                ptr::null_mut(),
                ptr::null_mut(),
            );
            status("encode", s)
        }
    }

    /// Sets `key` of the session to `value`, where it is open (it opens
    /// with the config's).
    fn set(&mut self, what: &str, key: CFStringRef, value: Cf) -> Result<(), VideoError> {
        if self.session.is_null() {
            return Ok(());
        }
        // SAFETY: the open session; it retains the value.
        status(what, unsafe {
            VTSessionSetProperty(self.session, key, value.0)
        })
    }

    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), VideoError> {
        let rate = number_i32(bits_per_second.min(i32::MAX as u32) as i32);
        // SAFETY: VideoToolbox's constant key.
        self.set(
            "bitrate",
            unsafe { kVTCompressionPropertyKey_AverageBitRate },
            rate,
        )?;
        self.config.bitrate = bits_per_second;
        Ok(())
    }

    pub fn set_frame_rate(&mut self, frame_rate: f64) -> Result<(), VideoError> {
        // SAFETY: VideoToolbox's constant key.
        let key = unsafe { kVTCompressionPropertyKey_ExpectedFrameRate };
        self.set("frame rate", key, number_f64(frame_rate))?;
        self.config.frame_rate = frame_rate;
        Ok(())
    }

    fn check(&self) -> Result<(), VideoError> {
        let mut out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        match out.error.take() {
            Some(e) => Err(VideoError::Encode(e)),
            None => Ok(()),
        }
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        self.check()?;
        let mut out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        Ok(out.packets.pop_front())
    }

    pub fn wait_packet(&mut self, timeout: Duration) -> Result<Option<Packet>, VideoError> {
        let out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        let (mut out, _) = self
            .shared
            .ready
            .wait_timeout_while(out, timeout, |o| o.packets.is_empty() && o.error.is_none())
            .unwrap_or_else(|e| e.into_inner());
        match out.error.take() {
            Some(e) => Err(VideoError::Encode(e)),
            None => Ok(out.packets.pop_front()),
        }
    }

    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        let out = self.shared.out.lock().unwrap_or_else(|e| e.into_inner());
        out.sets.clone()
    }

    pub fn flush(&mut self) -> Result<(), VideoError> {
        if !self.session.is_null() {
            // SAFETY: the open session; this waits for its callbacks.
            status("complete", unsafe {
                VTCompressionSessionCompleteFrames(self.session, TIME_INVALID)
            })?;
        }
        self.check()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if self.session.is_null() {
            return;
        }
        // SAFETY: the session is finished and invalidated before it is let
        // go, so no callback runs after; then the callback's reference to
        // the shared state is given back.
        unsafe {
            VTCompressionSessionCompleteFrames(self.session, TIME_INVALID);
            VTCompressionSessionInvalidate(self.session);
            CFRelease(self.session);
            drop(Arc::from_raw(self.refcon));
        }
    }
}
