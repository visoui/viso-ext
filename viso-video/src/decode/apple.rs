//! macOS and iOS: an `AVAssetReader` over the file's video track, its track
//! output asking for bi-planar Y′CbCr — `420v`, or `x420` (P010's layout)
//! for a 10-bit stream — so VideoToolbox decodes in hardware straight into
//! the planes handed out. A picture's pixel buffer is held locked for
//! reading until the next is asked for; nothing is copied.
//!
//! A reader reads forward only, so a seek starts a new one at the time
//! asked; it decodes from the sync frame before, and the frames up to the
//! one wanted are dropped by the caller.

use std::path::Path;
use std::ptr::NonNull;
use std::time::Duration;

use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::{
    AVAssetReader, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetTrack, AVMediaTypeVideo,
    AVURLAsset,
};
use objc2_core_foundation::{CFRetained, CFString, CFType};
use objc2_core_media::{
    CMFormatDescription, CMTime, CMTimeFlags, CMTimeRange,
    kCMFormatDescriptionExtension_BitsPerComponent,
    kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms,
    kCMFormatDescriptionExtension_TransferFunction, kCMFormatDescriptionExtension_YCbCrMatrix,
    kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG,
    kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ,
    kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4, kCMFormatDescriptionYCbCrMatrix_ITU_R_2020,
    kCMTimePositiveInfinity,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRowOfPlane,
    CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetPlaneCount, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress,
    CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
    kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
};
use objc2_foundation::{NSData, NSDictionary, NSNumber, NSString, NSURL};

use crate::{Codec, Nv12, Transfer, VideoError, VideoInfo, YuvMatrix};

/// How the stream's pictures are encoded, as its format description says.
#[derive(Debug, Clone, Copy)]
struct Colors {
    matrix: YuvMatrix,
    transfer: Transfer,
    wide: bool,
}

/// A decoded picture: its pixel buffer, locked for reading while held.
struct Held {
    buffer: CFRetained<CVPixelBuffer>,
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the buffer was locked read-only when it was held.
        unsafe { CVPixelBufferUnlockBaseAddress(&self.buffer, CVPixelBufferLockFlags::ReadOnly) };
    }
}

pub(crate) struct Decoder {
    asset: Retained<AVURLAsset>,
    track: Retained<AVAssetTrack>,
    reader: Retained<AVAssetReader>,
    output: Retained<AVAssetReaderTrackOutput>,
    colors: Colors,
    /// The track's start, which presentation times are counted from.
    start: Duration,
    held: Option<Held>,
}

// SAFETY: the asset, track, reader and output are used by one thread at a
// time, through `&mut self`; AVFoundation's readers may be driven from any
// thread so long as calls are not concurrent.
unsafe impl Send for Decoder {}

impl Decoder {
    pub(crate) fn open(path: &Path) -> Result<(Decoder, VideoInfo), VideoError> {
        let path = path
            .to_str()
            .ok_or_else(|| VideoError::Open(format!("`{}` is not UTF-8", path.display())))?;
        let url = NSURL::fileURLWithPath(&NSString::from_str(path));
        // SAFETY: the asset is made from a file URL with no options; its
        // tracks and their properties are read synchronously, which loads
        // them on this thread. The format descriptions an asset track
        // lists are `CMFormatDescription`s.
        let (asset, track, info, colors) = unsafe {
            let asset = AVURLAsset::URLAssetWithURL_options(&url, None);
            let video = AVMediaTypeVideo.ok_or(VideoError::Unsupported)?;
            #[allow(deprecated)]
            let tracks = asset.tracksWithMediaType(video);
            let track = tracks
                .firstObject()
                .ok_or_else(|| VideoError::Open(format!("`{path}` holds no video track")))?;
            let descriptions = track.formatDescriptions();
            let description = descriptions
                .firstObject()
                .ok_or_else(|| VideoError::Open(format!("`{path}` describes no video format")))?;
            let description = &*Retained::as_ptr(&description).cast::<CMFormatDescription>();
            let size = track.naturalSize();
            let range = track.timeRange();
            let frame_rate = f64::from(track.nominalFrameRate());
            let duration = seconds(range.duration).unwrap_or_default();
            let height = size.height.round() as u32;
            let colors = colors_of(description, height);
            let info = VideoInfo {
                width: size.width.round() as u32,
                height,
                frame_rate,
                duration,
                frames: VideoInfo::whole_frames(duration, frame_rate),
                codec: codec_of(description.media_sub_type()),
                transfer: colors.transfer,
                bit_depth: if colors.wide { 10 } else { 8 },
            };
            (asset, track, info, colors)
        };
        // SAFETY: a read of the loaded track's time range.
        let begin = seconds(unsafe { track.timeRange() }.start).unwrap_or_default();
        let (reader, output) = start(&asset, &track, colors, None)?;
        Ok((
            Decoder {
                asset,
                track,
                reader,
                output,
                colors,
                start: begin,
                held: None,
            },
            info,
        ))
    }

    pub(crate) fn rewind(&mut self, to: Duration) -> Result<(), VideoError> {
        self.held = None;
        // SAFETY: the old reader is cancelled before it is let go.
        unsafe { self.reader.cancelReading() };
        let at = self.start + to;
        let (reader, output) = start(&self.asset, &self.track, self.colors, Some(at))?;
        self.reader = reader;
        self.output = output;
        Ok(())
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        self.held = None;
        loop {
            // SAFETY: the output is the started reader's; a sample buffer it
            // hands over is owned by the `Retained`.
            let sample = unsafe { self.output.copyNextSampleBuffer() };
            let Some(sample) = sample else {
                // SAFETY: a read of the reader's state.
                return match unsafe { self.reader.status() } {
                    AVAssetReaderStatus::Failed => Err(VideoError::Decode(self.error())),
                    _ => Ok(None),
                };
            };
            // SAFETY: reads of a valid sample buffer; its image buffer is
            // a pixel buffer, the output having been asked for one.
            let (buffer, pts) = unsafe {
                let Some(buffer) = sample.image_buffer() else {
                    continue;
                };
                (buffer, seconds(sample.presentation_time_stamp()))
            };
            // SAFETY: locked read-only, and unlocked when the hold drops.
            if unsafe { CVPixelBufferLockBaseAddress(&buffer, CVPixelBufferLockFlags::ReadOnly) }
                != 0
            {
                return Err(VideoError::Decode("a picture could not be mapped".into()));
            }
            let pts = pts.unwrap_or_default().saturating_sub(self.start);
            self.held = Some(Held { buffer });
            return Ok(Some(pts));
        }
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        let held = self.held.as_ref()?;
        let buffer = &*held.buffer;
        let format = CVPixelBufferGetPixelFormatType(buffer);
        let wide = format == kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange;
        if !(wide || format == kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange)
            || CVPixelBufferGetPlaneCount(buffer) != 2
        {
            return None;
        }
        let plane = |i: usize| -> Option<(&[u8], usize)> {
            let base = NonNull::new(CVPixelBufferGetBaseAddressOfPlane(buffer, i).cast::<u8>())?;
            let stride = CVPixelBufferGetBytesPerRowOfPlane(buffer, i);
            let rows = CVPixelBufferGetHeightOfPlane(buffer, i);
            // SAFETY: the buffer is locked while held, and its plane `i`
            // is `rows` rows `stride` bytes apart from its base address.
            Some((
                unsafe { std::slice::from_raw_parts(base.as_ptr(), stride * rows) },
                stride,
            ))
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
            matrix: self.colors.matrix,
            full_range: false,
            left_chroma: true,
            wide,
            transfer: self.colors.transfer,
        })
    }

    fn error(&self) -> String {
        // SAFETY: a read of the reader's error.
        unsafe { self.reader.error() }
            .map(|e| e.localizedDescription().to_string())
            .unwrap_or_else(|| "the reader failed".to_owned())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.held = None;
        // SAFETY: a reader still reading is cancelled before it goes.
        unsafe { self.reader.cancelReading() };
    }
}

/// A reader of `track` decoding to the planes `colors` call for, from the
/// sync frame before `from`, a time on the track (a frame early, so the
/// frame on screen at it comes), to the end.
fn start(
    asset: &AVURLAsset,
    track: &AVAssetTrack,
    colors: Colors,
    from: Option<Duration>,
) -> Result<(Retained<AVAssetReader>, Retained<AVAssetReaderTrackOutput>), VideoError> {
    let format = if colors.wide {
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange
    } else {
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    };
    // SAFETY: CoreVideo's attribute name is a constant `CFString`,
    // toll-free bridged to `NSString`.
    let key = unsafe { &*(kCVPixelBufferPixelFormatTypeKey as *const CFString).cast::<NSString>() };
    let value = NSNumber::new_u32(format);
    let settings = NSDictionary::<NSString, AnyObject>::from_slices(&[key], &[&*value]);
    // SAFETY: the reader is made over a live asset and handed an output of
    // one of its tracks with video output settings; it is started once.
    unsafe {
        let reader = AVAssetReader::assetReaderWithAsset_error(asset)
            .map_err(|e| VideoError::Open(e.localizedDescription().to_string()))?;
        let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
            track,
            Some(&settings),
        );
        output.setAlwaysCopiesSampleData(false);
        if !reader.canAddOutput(&output) {
            return Err(VideoError::Unsupported);
        }
        reader.addOutput(&output);
        if let Some(at) = from {
            let back = Duration::from_secs_f64(1.0 / f64::from(track.nominalFrameRate().max(1.0)));
            reader.setTimeRange(CMTimeRange {
                start: CMTime::with_seconds(at.saturating_sub(back).as_secs_f64(), 90_000),
                duration: kCMTimePositiveInfinity,
            });
        }
        if !reader.startReading() {
            let why = reader
                .error()
                .map(|e| e.localizedDescription().to_string())
                .unwrap_or_else(|| "the reader did not start".to_owned());
            return Err(VideoError::Open(why));
        }
        Ok((reader, output))
    }
}

/// The codec a format description's media subtype names.
fn codec_of(subtype: u32) -> Codec {
    match &subtype.to_be_bytes() {
        b"avc1" | b"avc3" => Codec::H264,
        b"hvc1" | b"hev1" | b"dvh1" | b"dvhe" => Codec::Hevc,
        b"vp08" => Codec::Vp8,
        b"vp09" => Codec::Vp9,
        b"av01" => Codec::Av1,
        _ => Codec::Other,
    }
}

/// How `description` says its pictures are encoded: its matrix (by
/// `height` where it names none), transfer, and whether its samples are
/// deeper than 8 bits — by the bits it states, or the HEVC configuration's
/// luma depth.
///
/// # Safety
///
/// `description` is a live video format description.
unsafe fn colors_of(description: &CMFormatDescription, height: u32) -> Colors {
    // SAFETY: extensions of a live description, the keys CoreMedia's
    // constants.
    let ext = |key: &CFString| unsafe { description.extension(key) };
    let is = |value: &Option<CFRetained<CFType>>, name: &CFString| {
        value.as_deref().is_some_and(|v| *v == **name)
    };
    // SAFETY: the statics are CoreMedia's, alive for the program.
    let (matrix, transfer, bits, atoms) = unsafe {
        (
            ext(kCMFormatDescriptionExtension_YCbCrMatrix),
            ext(kCMFormatDescriptionExtension_TransferFunction),
            ext(kCMFormatDescriptionExtension_BitsPerComponent),
            ext(kCMFormatDescriptionExtension_SampleDescriptionExtensionAtoms),
        )
    };
    // SAFETY: as above.
    let matrix = unsafe {
        if is(&matrix, kCMFormatDescriptionYCbCrMatrix_ITU_R_2020) {
            YuvMatrix::Bt2020
        } else if is(&matrix, kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4) {
            YuvMatrix::Bt601
        } else if matrix.is_some() || height >= 720 {
            YuvMatrix::Bt709
        } else {
            YuvMatrix::Bt601
        }
    };
    // SAFETY: as above.
    let transfer = unsafe {
        if is(
            &transfer,
            kCMFormatDescriptionTransferFunction_SMPTE_ST_2084_PQ,
        ) {
            Transfer::Pq
        } else if is(
            &transfer,
            kCMFormatDescriptionTransferFunction_ITU_R_2100_HLG,
        ) {
            Transfer::Hlg
        } else {
            Transfer::Sdr
        }
    };
    // Property-list values are toll-free bridged to Foundation's.
    let object = |v: &CFType| -> &AnyObject {
        // SAFETY: every CoreFoundation property-list object is an
        // Objective-C object.
        unsafe { &*(v as *const CFType).cast::<AnyObject>() }
    };
    let stated = bits
        .as_deref()
        .and_then(|b| object(b).downcast_ref::<NSNumber>())
        .map(|n| n.as_i32());
    let hevc_depth = atoms
        .as_deref()
        .and_then(|a| object(a).downcast_ref::<NSDictionary>())
        .and_then(|atoms| atoms.objectForKey(&NSString::from_str("hvcC")))
        .and_then(|c| c.downcast::<NSData>().ok())
        .and_then(|c| c.to_vec().get(17).map(|d| 8 + i32::from(d & 7)));
    let depth = stated.or(hevc_depth).unwrap_or(8);
    Colors {
        matrix,
        transfer,
        wide: depth > 8,
    }
}

/// A time in seconds; `None` for one invalid, indefinite or negative.
fn seconds(time: CMTime) -> Option<Duration> {
    if !time.flags.contains(CMTimeFlags::Valid) || time.flags.contains(CMTimeFlags::Indefinite) {
        return None;
    }
    // SAFETY: a pure conversion of a valid time.
    let s = unsafe { time.seconds() };
    (s.is_finite() && s >= 0.0).then(|| Duration::from_secs_f64(s))
}
