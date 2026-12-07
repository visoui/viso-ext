//! Windows: Media Foundation's source reader over the file's first video
//! stream, asked for NV12, or P010 for a 10-bit stream. Hardware decoder
//! transforms are allowed, and the reader is handed a Direct3D 11 device
//! with video support where one opens, so a GPU's decoder (DXVA) does the
//! work; the reader then reads each picture back into memory at hand. A
//! picture's buffer is held locked until the next is read.
//!
//! A seek moves the reader to the sync frame at or before the time asked
//! (a frame early, so the frame on screen at it comes); the caller drops
//! what comes before the frame it wants.

use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION,
    D3D11CreateDevice, ID3D11Device, ID3D11Multithread,
};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFAttributes, IMFDXGIDeviceManager, IMFMediaBuffer, IMFSourceReader,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE,
    MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PROFILE, MF_MT_YUV_MATRIX,
    MF_PD_DURATION, MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_D3D_MANAGER, MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MF_VERSION, MFCreateAttributes, MFCreateDXGIDeviceManager,
    MFCreateMediaType, MFCreateSourceReaderFromURL, MFMediaType_Video, MFNominalRange_0_255,
    MFSTARTUP_FULL, MFStartup, MFT_CATEGORY_VIDEO_DECODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_SORTANDFILTER, MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoFormat_P010, MFVideoFormat_VP80, MFVideoFormat_VP90, MFVideoTransFunc_2084,
    MFVideoTransFunc_HLG, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT2020_10,
    MFVideoTransferMatrix_BT2020_12,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Variant::VT_I8;
use windows::core::{GUID, HSTRING, Interface};

use crate::{Codec, Engine, Nv12, Transfer, VideoError, VideoInfo, YuvMatrix};

/// `eAVEncH265VProfile_Main_420_10`.
const HEVC_MAIN_10: u32 = 2;
/// VP9's profile 2: 10 or 12 bits, 4:2:0.
const VP9_PROFILE_2: u32 = 2;

const STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

/// How the reader's pictures lie and are encoded.
#[derive(Debug, Clone, Copy)]
struct Format {
    width: u32,
    height: u32,
    /// The rows the buffer holds for luma, the picture's or more.
    rows: u32,
    stride: usize,
    wide: bool,
    matrix: YuvMatrix,
    full_range: bool,
    transfer: Transfer,
}

/// A picture read: its contiguous buffer, locked while held.
struct Held {
    buffer: IMFMediaBuffer,
    data: *const u8,
    len: usize,
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the buffer was locked when it was held.
        let _ = unsafe { self.buffer.Unlock() };
    }
}

pub(crate) struct Decoder {
    reader: IMFSourceReader,
    /// The device the reader decodes on, kept alive with it.
    _device: Option<(ID3D11Device, IMFDXGIDeviceManager)>,
    format: Format,
    /// A frame's length, which a seek starts that much early by.
    frame: Duration,
    held: Option<Held>,
}

// SAFETY: the reader and its device are free-threaded COM objects in the
// multithreaded apartment; the decoder's own state is reached only through
// `&mut self`.
unsafe impl Send for Decoder {}

/// Starts Media Foundation for the process, and COM on this thread.
pub(crate) fn start() -> Result<(), VideoError> {
    static STARTED: OnceLock<bool> = OnceLock::new();
    // SAFETY: COM joins this thread to the multithreaded apartment (or
    // finds it already joined); Media Foundation starts once.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        STARTED
            .get_or_init(|| MFStartup(MF_VERSION, MFSTARTUP_FULL).is_ok())
            .then_some(())
            .ok_or(VideoError::Unsupported)
    }
}

/// The decoder transforms a stream decoder drives: synchronous ones, best
/// first; asynchronous and hardware ones are left out.
const DECODERS: MFT_ENUM_FLAG =
    MFT_ENUM_FLAG(MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);

/// The activation objects of the transforms of `category` that `flags`
/// enumerate, from video of the subtype `input` to video of `output`, in
/// Media Foundation's order; none where the enumeration fails.
pub(crate) fn transforms(
    category: GUID,
    flags: MFT_ENUM_FLAG,
    input: GUID,
    output: GUID,
) -> Vec<IMFActivate> {
    let [input, output] = [input, output].map(|subtype| MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    });
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: the enumeration fills a COM-allocated array of `count`
    // activation objects; each is moved out of it (its reference with it)
    // before the array is freed.
    unsafe {
        let listed = MFTEnumEx(
            category,
            flags,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        );
        if listed.is_err() || list.is_null() {
            return Vec::new();
        }
        let taken = (0..count as usize)
            .filter_map(|i| (*list.add(i)).take())
            .collect();
        CoTaskMemFree(Some(list as *const _));
        taken
    }
}

/// The subtype of `codec`'s coded stream, of the codecs streamed.
fn coded_format(codec: Codec) -> Option<GUID> {
    match codec {
        Codec::H264 => Some(MFVideoFormat_H264),
        Codec::Hevc => Some(MFVideoFormat_HEVC),
        Codec::Av1 => Some(MFVideoFormat_AV1),
        _ => None,
    }
}

/// Where this device decodes `codec`'s streams: in software, where a
/// decoder transform the stream decoder takes decodes them to NV12. It
/// hands the transform no Direct3D device, so none decodes on the GPU.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    let coded = coded_format(codec)?;
    start().ok()?;
    let found = transforms(
        MFT_CATEGORY_VIDEO_DECODER,
        DECODERS,
        coded,
        MFVideoFormat_NV12,
    );
    (!found.is_empty()).then_some(Engine::Software)
}

/// A hardware Direct3D 11 device with video support and a DXGI manager
/// over it, for the reader's decoder; `None` where none opens.
fn video_device() -> Option<(ID3D11Device, IMFDXGIDeviceManager)> {
    // SAFETY: a device is made on the default adapter and handed to a new
    // manager under its reset token; it is made thread-protected first,
    // as Media Foundation uses it from its own threads.
    unsafe {
        let mut device = None;
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_VIDEO_SUPPORT | D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )
        .ok()?;
        let device = device?;
        if let Ok(threads) = device.cast::<ID3D11Multithread>() {
            let _ = threads.SetMultithreadProtected(true);
        }
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager).ok()?;
        let manager = manager?;
        manager.ResetDevice(&device, token).ok()?;
        Some((device, manager))
    }
}

fn failed(e: windows::core::Error) -> VideoError {
    VideoError::Decode(e.message())
}

impl Decoder {
    pub(crate) fn open(path: &Path) -> Result<(Decoder, VideoInfo), VideoError> {
        start()?;
        let open = |e: windows::core::Error| VideoError::Open(e.message());
        let device = video_device();
        // SAFETY: Media Foundation calls on live objects made here; the
        // attribute keys and values are Media Foundation's own.
        unsafe {
            let mut attributes: Option<IMFAttributes> = None;
            MFCreateAttributes(&mut attributes, 3).map_err(open)?;
            let attributes = attributes.ok_or(VideoError::Unsupported)?;
            attributes
                .SetUINT32(&MF_READWRITE_ENABLE_HARDWARE_TRANSFORMS, 1)
                .map_err(open)?;
            attributes
                .SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1)
                .map_err(open)?;
            if let Some((_, manager)) = &device {
                attributes
                    .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, manager)
                    .map_err(open)?;
            }
            let url = HSTRING::from(path.as_os_str());
            let reader = MFCreateSourceReaderFromURL(&url, &attributes).map_err(open)?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(open)?;
            reader.SetStreamSelection(STREAM, true).map_err(|_| {
                VideoError::Open(format!("`{}` holds no video stream", path.display()))
            })?;
            let native = reader.GetNativeMediaType(STREAM, 0).map_err(open)?;
            let subtype = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            let codec = codec_of(subtype);
            let (width, height) = halves(native.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
            let (num, den) = halves(native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or(0));
            let frame_rate = if num > 0 && den > 0 {
                f64::from(num) / f64::from(den)
            } else {
                0.0
            };
            let transfer = match native.GetUINT32(&MF_MT_TRANSFER_FUNCTION) {
                Ok(t) if t == MFVideoTransFunc_2084.0 as u32 => Transfer::Pq,
                Ok(t) if t == MFVideoTransFunc_HLG.0 as u32 => Transfer::Hlg,
                _ => Transfer::Sdr,
            };
            let matrix = match native.GetUINT32(&MF_MT_YUV_MATRIX) {
                Ok(m) if m == MFVideoTransferMatrix_BT601.0 as u32 => YuvMatrix::Bt601,
                Ok(m)
                    if m == MFVideoTransferMatrix_BT2020_10.0 as u32
                        || m == MFVideoTransferMatrix_BT2020_12.0 as u32 =>
                {
                    YuvMatrix::Bt2020
                }
                Ok(_) => YuvMatrix::Bt709,
                Err(_) if height >= 720 => YuvMatrix::Bt709,
                Err(_) => YuvMatrix::Bt601,
            };
            let full_range = native
                .GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE)
                .is_ok_and(|r| r == MFNominalRange_0_255.0 as u32);
            let profile = native.GetUINT32(&MF_MT_VIDEO_PROFILE).ok();
            let wide = match codec {
                Codec::Hevc => profile == Some(HEVC_MAIN_10) || transfer.is_hdr(),
                Codec::Vp9 => profile == Some(VP9_PROFILE_2) || transfer.is_hdr(),
                _ => transfer.is_hdr(),
            };
            let wanted = MFCreateMediaType().map_err(open)?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .map_err(open)?;
            let output = if wide {
                MFVideoFormat_P010
            } else {
                MFVideoFormat_NV12
            };
            wanted.SetGUID(&MF_MT_SUBTYPE, &output).map_err(open)?;
            reader
                .SetCurrentMediaType(STREAM, None, &wanted)
                .map_err(|_| VideoError::Unsupported)?;
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .map(|v| Duration::from_nanos(v.Anonymous.Anonymous.Anonymous.uhVal * 100))
                .unwrap_or_default();
            let mut decoder = Decoder {
                reader,
                _device: device,
                format: Format {
                    width,
                    height,
                    rows: height,
                    stride: 0,
                    wide,
                    matrix,
                    full_range,
                    transfer,
                },
                frame: if frame_rate > 0.0 {
                    Duration::from_secs_f64(1.0 / frame_rate)
                } else {
                    Duration::ZERO
                },
                held: None,
            };
            decoder.read_layout()?;
            let info = VideoInfo {
                width,
                height,
                frame_rate,
                duration,
                frames: VideoInfo::whole_frames(duration, frame_rate),
                codec,
                transfer,
                bit_depth: if wide { 10 } else { 8 },
            };
            Ok((decoder, info))
        }
    }

    /// Reads where the reader's pictures lie from its current output type:
    /// the rows it allocates (a decoder pads them to its block size) and
    /// the bytes between them.
    fn read_layout(&mut self) -> Result<(), VideoError> {
        // SAFETY: reads of the reader's current output type.
        unsafe {
            let current = self.reader.GetCurrentMediaType(STREAM).map_err(failed)?;
            let (w, rows) = halves(current.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
            let bytes = if self.format.wide { 2 } else { 1 };
            let stride = current
                .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                .map(|s| (s as i32).unsigned_abs() as usize)
                .unwrap_or(w as usize * bytes);
            self.format.rows = rows.max(self.format.height);
            self.format.stride = stride.max(self.format.width as usize * bytes);
        }
        Ok(())
    }

    pub(crate) fn rewind(&mut self, to: Duration) -> Result<(), VideoError> {
        self.held = None;
        let at = to.saturating_sub(self.frame);
        let mut position = PROPVARIANT::default();
        // SAFETY: a 64-bit integer variant, in 100 ns units, owning no
        // memory; the reader moves to it.
        unsafe {
            let value = &mut position.Anonymous.Anonymous;
            value.vt = VT_I8;
            value.Anonymous.hVal = (at.as_nanos() / 100) as i64;
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &position)
                .map_err(failed)
        }
    }

    pub(crate) fn advance(&mut self) -> Result<Option<Duration>, VideoError> {
        self.held = None;
        loop {
            let (mut flags, mut time, mut sample) = (0u32, 0i64, None);
            // SAFETY: a synchronous read of the selected stream into locals.
            unsafe {
                self.reader
                    .ReadSample(
                        STREAM,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut time),
                        Some(&mut sample),
                    )
                    .map_err(failed)?;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(VideoError::Decode("the source reader failed".into()));
            }
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.read_layout()?;
            }
            let Some(sample) = sample else {
                if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                    return Ok(None);
                }
                continue;
            };
            // SAFETY: the sample's buffers joined into one, locked for
            // reading and unlocked when the hold drops.
            unsafe {
                let buffer = sample.ConvertToContiguousBuffer().map_err(failed)?;
                let (mut data, mut len) = (std::ptr::null_mut(), 0u32);
                buffer
                    .Lock(&mut data, None, Some(&mut len))
                    .map_err(failed)?;
                self.held = Some(Held {
                    buffer,
                    data,
                    len: len as usize,
                });
            }
            return Ok(Some(Duration::from_nanos(time.max(0) as u64 * 100)));
        }
    }

    pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
        let held = self.held.as_ref()?;
        if held.data.is_null() {
            return None;
        }
        let f = self.format;
        // SAFETY: the buffer is locked while held, `len` bytes from `data`.
        let bytes = unsafe { std::slice::from_raw_parts(held.data, held.len) };
        let chroma = f.stride * f.rows as usize;
        let y = bytes.get(..f.stride * f.height as usize)?;
        let uv = bytes.get(chroma..chroma + f.stride * f.height.div_ceil(2) as usize)?;
        Some(Nv12 {
            width: f.width,
            height: f.height,
            y,
            y_stride: f.stride,
            uv,
            uv_stride: f.stride,
            matrix: f.matrix,
            full_range: f.full_range,
            left_chroma: true,
            wide: f.wide,
            transfer: f.transfer,
        })
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        self.held = None;
    }
}

/// A packed attribute's high and low halves: width and height, numerator
/// and denominator.
fn halves(packed: u64) -> (u32, u32) {
    ((packed >> 32) as u32, packed as u32)
}

fn codec_of(subtype: GUID) -> Codec {
    match subtype {
        s if s == MFVideoFormat_H264 => Codec::H264,
        s if s == MFVideoFormat_HEVC => Codec::Hevc,
        s if s == MFVideoFormat_VP80 => Codec::Vp8,
        s if s == MFVideoFormat_VP90 => Codec::Vp9,
        s if s == MFVideoFormat_AV1 => Codec::Av1,
        _ => Codec::Other,
    }
}

pub(crate) use transform::Stream;

/// A stream's packets through a Media Foundation decoder transform.
mod transform {
    use std::borrow::Cow;
    use std::collections::VecDeque;
    use std::mem::ManuallyDrop;
    use std::ptr;
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::VARIANT_TRUE;
    use windows::Win32::Media::MediaFoundation::{
        CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate, IMFSample, IMFTransform,
        MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE,
        MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE,
        MF_MT_SUBTYPE, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
        MFT_CATEGORY_VIDEO_DECODER, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
        MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM,
        MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_NV12,
        MFVideoFormat_P010, MFVideoInterlace_Progressive,
    };
    use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VT_BOOL};
    use windows::core::{GUID, Interface};

    use super::{DECODERS, Format, Held, coded_format, failed, halves, start, transforms};
    use crate::decode::stream::StreamFormat;
    use crate::encode::{nal, obu};
    use crate::{Codec, Nv12, Packet, ParameterSets, VideoError, YuvMatrix};

    /// Between two looks for a picture.
    const POLL: Duration = Duration::from_micros(250);

    pub(crate) struct Stream {
        codec: Codec,
        activate: IMFActivate,
        mft: IMFTransform,
        /// The bytes an output sample this side makes holds, where the
        /// transform makes none.
        out_size: Option<u32>,
        format: Format,
        /// The parameter sets, which lead the first packet.
        sets: Option<ParameterSets>,
        pictures: VecDeque<(IMFSample, Duration)>,
        held: Option<Held>,
    }

    // SAFETY: the transform is made in the multithreaded apartment; the
    // stream's state is reached only through `&mut self`.
    unsafe impl Send for Stream {}

    impl Stream {
        pub(crate) fn new(f: &StreamFormat) -> Result<Stream, VideoError> {
            let coded = coded_format(f.codec).ok_or(VideoError::Unsupported)?;
            start()?;
            let raw = if f.wide() {
                MFVideoFormat_P010
            } else {
                MFVideoFormat_NV12
            };
            let candidates = transforms(MFT_CATEGORY_VIDEO_DECODER, DECODERS, coded, raw);
            let bytes = if f.wide() { 2 } else { 1 };
            let format = Format {
                width: f.width,
                height: f.height,
                rows: f.height,
                stride: f.width as usize * bytes,
                wide: f.wide(),
                matrix: if f.wide() {
                    YuvMatrix::Bt2020
                } else {
                    YuvMatrix::Bt709
                },
                full_range: false,
                transfer: f.transfer,
            };
            for activate in candidates {
                // SAFETY: the transform is made, its types set and its
                // stream started through its own interfaces; one that
                // refuses is shut down again.
                let made = unsafe {
                    (|| -> windows::core::Result<Stream> {
                        let mft: IMFTransform = activate.ActivateObject()?;
                        if let Ok(api) = mft.cast::<ICodecAPI>() {
                            let mut on = VARIANT::default();
                            let inner: &mut VARIANT_0_0 = &mut on.Anonymous.Anonymous;
                            inner.vt = VT_BOOL;
                            inner.Anonymous.boolVal = VARIANT_TRUE;
                            let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &on);
                        }
                        let t = MFCreateMediaType()?;
                        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
                        t.SetGUID(&MF_MT_SUBTYPE, &coded)?;
                        t.SetUINT64(
                            &MF_MT_FRAME_SIZE,
                            (u64::from(f.width) << 32) | u64::from(f.height),
                        )?;
                        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
                        mft.SetInputType(0, &t, 0)?;
                        let mut stream = Stream {
                            codec: f.codec,
                            activate: activate.clone(),
                            mft,
                            out_size: None,
                            format,
                            sets: Some(f.sets.clone()),
                            pictures: VecDeque::new(),
                            held: None,
                        };
                        stream.choose_output(raw)?;
                        stream
                            .mft
                            .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                        stream
                            .mft
                            .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
                        Ok(stream)
                    })()
                };
                match made {
                    Ok(stream) => return Ok(stream),
                    // SAFETY: the activation's object, shut down once.
                    Err(_) => unsafe {
                        let _ = activate.ShutdownObject();
                    },
                }
            }
            Err(VideoError::Unsupported)
        }

        /// Sets the transform's output to the `raw` type it offers, and
        /// reads how its pictures lie.
        fn choose_output(&mut self, raw: GUID) -> windows::core::Result<()> {
            // SAFETY: the transform's offered types, one set back; reads of
            // it and of its stream info.
            unsafe {
                let mut i = 0;
                let chosen = loop {
                    let t = self.mft.GetOutputAvailableType(0, i)?;
                    if t.GetGUID(&MF_MT_SUBTYPE)? == raw {
                        break t;
                    }
                    i += 1;
                };
                self.mft.SetOutputType(0, &chosen, 0)?;
                let (w, rows) = halves(chosen.GetUINT64(&MF_MT_FRAME_SIZE).unwrap_or(0));
                let bytes = if self.format.wide { 2 } else { 1 };
                let stride = chosen
                    .GetUINT32(&MF_MT_DEFAULT_STRIDE)
                    .map(|s| (s as i32).unsigned_abs() as usize)
                    .unwrap_or(w as usize * bytes);
                self.format.rows = rows.max(self.format.height);
                self.format.stride = stride.max(self.format.width as usize * bytes);
                let info = self.mft.GetOutputStreamInfo(0)?;
                self.out_size = (info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 == 0)
                    .then(|| {
                        info.cbSize
                            .max((self.format.stride * rows as usize * 3 / 2) as u32)
                    });
            }
            Ok(())
        }

        pub(crate) fn push(&mut self, packet: &Packet) -> Result<(), VideoError> {
            let sets = self.sets.take();
            let bytes = match self.codec {
                Codec::Av1 => temporal_unit(&packet.data, sets.as_ref()),
                _ => Cow::Owned(nal::annex_b(&packet.data, sets.as_ref())),
            };
            // SAFETY: a new buffer filled with the packet while locked, in a
            // sample at the packet's time.
            let sample = unsafe {
                (|| -> windows::core::Result<IMFSample> {
                    let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
                    let mut data = ptr::null_mut();
                    buffer.Lock(&mut data, None, None)?;
                    ptr::copy_nonoverlapping(bytes.as_ptr(), data, bytes.len());
                    buffer.Unlock()?;
                    buffer.SetCurrentLength(bytes.len() as u32)?;
                    let sample = MFCreateSample()?;
                    sample.AddBuffer(&buffer)?;
                    sample.SetSampleTime((packet.pts.as_nanos() / 100) as i64)?;
                    Ok(sample)
                })()
            }
            .map_err(failed)?;
            loop {
                // SAFETY: a packet for the started transform.
                match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
                    Ok(()) => break,
                    Err(e) if e.code() == MF_E_NOTACCEPTING => {
                        if !self.output()? {
                            return Err(VideoError::Decode("the decoder takes no input".into()));
                        }
                    }
                    Err(e) => return Err(failed(e)),
                }
            }
            while self.output()? {}
            Ok(())
        }

        /// Takes one picture out of the transform into the queue; `false`
        /// when it needs more input first.
        fn output(&mut self) -> Result<bool, VideoError> {
            loop {
                let ours = match self.out_size {
                    // SAFETY: an empty sample over a buffer the transform
                    // fills.
                    Some(size) => Some(unsafe {
                        let sample = MFCreateSample().map_err(failed)?;
                        let buffer = MFCreateMemoryBuffer(size).map_err(failed)?;
                        sample.AddBuffer(&buffer).map_err(failed)?;
                        sample
                    }),
                    None => None,
                };
                let mut out = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(ours),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0;
                // SAFETY: one output buffer for the transform's only
                // stream; its sample and events are taken back after.
                let result = unsafe { self.mft.ProcessOutput(0, &mut out, &mut status) };
                // SAFETY: as above, each taken once.
                let (sample, _events) = unsafe {
                    (
                        ManuallyDrop::take(&mut out[0].pSample),
                        ManuallyDrop::take(&mut out[0].pEvents),
                    )
                };
                match result {
                    Ok(()) => {
                        if let Some(sample) = sample {
                            // SAFETY: a read of the sample's time.
                            let time = unsafe { sample.GetSampleTime() }.unwrap_or(0);
                            self.pictures.push_back((
                                sample,
                                Duration::from_nanos(time.max(0) as u64 * 100),
                            ));
                        }
                        return Ok(true);
                    }
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let raw = if self.format.wide {
                            MFVideoFormat_P010
                        } else {
                            MFVideoFormat_NV12
                        };
                        self.choose_output(raw).map_err(failed)?;
                    }
                    Err(e) => return Err(failed(e)),
                }
            }
        }

        pub(crate) fn advance(
            &mut self,
            deadline: Instant,
        ) -> Result<Option<Duration>, VideoError> {
            self.held = None;
            loop {
                if let Some((sample, pts)) = self.pictures.pop_front() {
                    // SAFETY: the sample's buffers joined into one, locked
                    // for reading and unlocked when the hold drops.
                    unsafe {
                        let buffer = sample.ConvertToContiguousBuffer().map_err(failed)?;
                        let (mut data, mut len) = (ptr::null_mut(), 0u32);
                        buffer
                            .Lock(&mut data, None, Some(&mut len))
                            .map_err(failed)?;
                        self.held = Some(Held {
                            buffer,
                            data,
                            len: len as usize,
                        });
                    }
                    return Ok(Some(pts));
                }
                // A synchronous transform makes pictures only as it is fed;
                // what it has is out already.
                while self.output()? {}
                if self.pictures.is_empty() {
                    if Instant::now() >= deadline {
                        return Ok(None);
                    }
                    std::thread::sleep(POLL);
                }
            }
        }

        pub(crate) fn picture(&self) -> Option<Nv12<'_>> {
            let held = self.held.as_ref()?;
            if held.data.is_null() {
                return None;
            }
            let f = self.format;
            // SAFETY: the buffer is locked while held, `len` bytes from
            // `data`.
            let bytes = unsafe { std::slice::from_raw_parts(held.data, held.len) };
            let chroma = f.stride * f.rows as usize;
            let y = bytes.get(..f.stride * f.height as usize)?;
            let uv = bytes.get(chroma..chroma + f.stride * f.height.div_ceil(2) as usize)?;
            Some(Nv12 {
                width: f.width,
                height: f.height,
                y,
                y_stride: f.stride,
                uv,
                uv_stride: f.stride,
                matrix: f.matrix,
                full_range: f.full_range,
                left_chroma: true,
                wide: f.wide,
                transfer: f.transfer,
            })
        }
    }

    /// The AV1 temporal unit `data` as the transform takes it, as a file's
    /// sample: its OBUs with their sizes, led by the sequence header of
    /// `sets` where it holds none of its own.
    fn temporal_unit<'a>(data: &'a [u8], sets: Option<&ParameterSets>) -> Cow<'a, [u8]> {
        match sets {
            Some(s) if !obu::obus(data).any(|o| o.kind == obu::SEQUENCE_HEADER) => {
                Cow::Owned([&s.sps[..], data].concat())
            }
            _ => Cow::Borrowed(data),
        }
    }

    impl Drop for Stream {
        fn drop(&mut self) {
            self.held = None;
            // SAFETY: the transform's streaming ends and its object is shut
            // down once, with no call after.
            unsafe {
                let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
                let _ = self.activate.ShutdownObject();
            }
        }
    }
}
