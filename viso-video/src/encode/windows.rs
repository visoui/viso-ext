//! Windows: a Media Foundation encoder transform, the first that takes the
//! stream: hardware ones (the GPU's encoder) first, then Microsoft's
//! software ones. Hardware transforms run asynchronously, asking for input
//! and announcing output through their events; software ones are driven
//! in step. Either way pictures come out in the order they went in, never
//! reordered (no B pictures), each packet as soon as it is coded. The mean
//! bitrate changes on the running transform (`ICodecAPI`); its frame rate
//! is its media types', fixed while it streams.
//!
//! An AV1 transform's temporal units lose their delimiters and padding;
//! each keyframe's is led by the stream's sequence header, kept from the
//! first that brings one (or from the output type).

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::ptr;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::VARIANT_TRUE;
use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize,
    CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFActivate,
    IMFMediaEventGenerator, IMFMediaType, IMFSample, IMFTransform, METransformDrainComplete,
    METransformHaveOutput, METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_EVENT_FLAG_NO_WAIT,
    MF_LOW_LATENCY, MF_MT_AVG_BITRATE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE,
    MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE,
    MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION, MF_MT_VIDEO_NOMINAL_RANGE,
    MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFNominalRange_16_235, MFSampleExtension_CleanPoint, MFT_CATEGORY_VIDEO_ENCODER, MFT_ENUM_FLAG,
    MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_OF_STREAM, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES,
    MFVideoFormat_AV1, MFVideoFormat_H264, MFVideoFormat_HEVC, MFVideoFormat_NV12,
    MFVideoFormat_P010, MFVideoInterlace_Progressive, MFVideoPrimaries_BT709,
    MFVideoPrimaries_BT2020, MFVideoTransFunc_709, MFVideoTransFunc_2084, MFVideoTransFunc_HLG,
    MFVideoTransferMatrix_BT709, MFVideoTransferMatrix_BT2020_10, eAVEncAV1VProfile_Main_420_8,
    eAVEncCommonRateControlMode_CBR, eAVEncCommonRateControlMode_UnconstrainedVBR,
    eAVEncH264VProfile_Base, eAVEncH264VProfile_ConstrainedBase, eAVEncH264VProfile_High,
    eAVEncH264VProfile_Main, eAVEncH265VProfile_Main_420_8, eAVEncH265VProfile_Main_420_10,
};
use windows::Win32::System::Variant::{VARIANT, VARIANT_0_0, VT_BOOL, VT_UI4};
use windows::core::{GUID, Interface};

use super::{EncoderConfig, H264Profile, Packet, ParameterSets, Picture, bgra_to_nv12, nal, obu};
use crate::decode::windows::{start, transforms};
use crate::{Codec, Engine, Transfer, VideoError};

/// How long a push or a drain waits on a transform that does nothing.
const STALLED: Duration = Duration::from_secs(5);
/// Between two looks at an asynchronous transform's events.
const POLL: Duration = Duration::from_micros(250);

/// The hardware encoder transforms, by their merit.
const HARDWARE: MFT_ENUM_FLAG =
    MFT_ENUM_FLAG(MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SORTANDFILTER.0);
/// The software ones, driven in step or asynchronously.
const SOFTWARE: MFT_ENUM_FLAG = MFT_ENUM_FLAG(
    MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0 | MFT_ENUM_FLAG_SORTANDFILTER.0,
);

/// Where this device codes `codec`'s streams: in hardware where a hardware
/// encoder transform codes NV12 pictures to it (an encoder tries those
/// first), else in software where a software one does.
pub(crate) fn probe(codec: Codec) -> Option<Engine> {
    if !matches!(codec, Codec::H264 | Codec::Hevc | Codec::Av1) {
        return None;
    }
    start().ok()?;
    let found = |flags| {
        !transforms(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            MFVideoFormat_NV12,
            coded_format(codec),
        )
        .is_empty()
    };
    if found(HARDWARE) {
        Some(Engine::Hardware)
    } else if found(SOFTWARE) {
        Some(Engine::Software)
    } else {
        None
    }
}

pub struct Encoder {
    config: EncoderConfig,
    activate: IMFActivate,
    mft: IMFTransform,
    /// An asynchronous transform's events; `None` for one driven in step.
    events: Option<IMFMediaEventGenerator>,
    api: Option<ICodecAPI>,
    /// Inputs an asynchronous transform asked for and has not been given.
    wanted: u32,
    /// An asynchronous transform's drain has completed.
    drained: bool,
    /// The transform makes its own output samples.
    provides: bool,
    /// The bytes an output sample this side makes holds.
    out_size: u32,
    sets: Option<ParameterSets>,
    packets: VecDeque<Packet>,
    scratch: (Vec<u8>, Vec<u8>),
}

// SAFETY: Media Foundation's transforms are made in the multithreaded
// apartment and are free-threaded; the encoder's own state is reached only
// through `&mut self`.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(config: &EncoderConfig) -> Result<Encoder, VideoError> {
        start()?;
        let input = if config.depth() == 10 {
            MFVideoFormat_P010
        } else {
            MFVideoFormat_NV12
        };
        let coded = coded_format(config.codec);
        // Hardware transforms first, then software ones (listed only once
        // every hardware one refused); the first that takes the stream
        // codes it.
        let candidates = [HARDWARE, SOFTWARE]
            .into_iter()
            .flat_map(|flags| transforms(MFT_CATEGORY_VIDEO_ENCODER, flags, input, coded));
        for activate in candidates {
            if let Some(encoder) = Encoder::open(config, activate) {
                return Ok(encoder);
            }
        }
        Err(VideoError::Unsupported)
    }

    /// The transform `activate` makes, set up for `config`; `None` where it
    /// refuses any of it.
    fn open(config: &EncoderConfig, activate: IMFActivate) -> Option<Encoder> {
        // SAFETY: the transform is made, set up and started through its
        // own interfaces; one that refuses is shut down again.
        unsafe {
            let mft: IMFTransform = activate.ActivateObject().ok()?;
            let ready = (|| -> windows::core::Result<Encoder> {
                let attributes = mft.GetAttributes()?;
                let events = if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    Some(mft.cast::<IMFMediaEventGenerator>()?)
                } else {
                    None
                };
                if config.realtime {
                    let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
                }
                let api = mft.cast::<ICodecAPI>().ok();
                if let Some(api) = &api {
                    // Rate control before the types: some encoders fix
                    // their output type from it.
                    let mode = if config.realtime {
                        eAVEncCommonRateControlMode_CBR.0
                    } else {
                        eAVEncCommonRateControlMode_UnconstrainedVBR.0
                    };
                    let _ = api.SetValue(&CODECAPI_AVEncCommonRateControlMode, &uint(mode as u32));
                    let _ = api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &uint(config.bitrate));
                    let _ =
                        api.SetValue(&CODECAPI_AVEncMPVGOPSize, &uint(config.keyframe_interval));
                    let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &uint(0));
                    if config.realtime {
                        let _ = api.SetValue(&CODECAPI_AVLowLatencyMode, &boolean());
                    }
                }
                // The output type first: an encoder offers its input types
                // for the stream it is to make. One that does not name
                // Constrained Baseline is asked for Baseline, which
                // Microsoft's codes with the constrained tools only; an AV1
                // one that refuses the profile is asked for none.
                let set = mft.SetOutputType(0, &output_type(config, false)?, 0);
                let plainer = match config.codec {
                    Codec::H264 => config.profile == H264Profile::ConstrainedBaseline,
                    Codec::Av1 => true,
                    _ => false,
                };
                if set.is_err() && plainer {
                    mft.SetOutputType(0, &output_type(config, true)?, 0)?;
                } else {
                    set?;
                }
                mft.SetInputType(0, &input_type(config)?, 0)?;
                let mut encoder = Encoder {
                    config: *config,
                    activate: activate.clone(),
                    mft: mft.clone(),
                    events,
                    api,
                    wanted: 0,
                    drained: false,
                    provides: false,
                    out_size: 0,
                    sets: None,
                    packets: VecDeque::new(),
                    scratch: (Vec::new(), Vec::new()),
                };
                encoder.stream_info()?;
                encoder.sets = sequence_header(&mft, config.codec);
                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
                Ok(encoder)
            })();
            match ready {
                Ok(encoder) => Some(encoder),
                Err(_) => {
                    let _ = activate.ShutdownObject();
                    None
                }
            }
        }
    }

    /// Reads whether the transform makes its output samples, and how big
    /// one this side makes must be.
    fn stream_info(&mut self) -> windows::core::Result<()> {
        // SAFETY: a query of the transform's only output stream.
        let info = unsafe { self.mft.GetOutputStreamInfo(0)? };
        self.provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
        let (w, h) = (self.config.width, self.config.height);
        self.out_size = info.cbSize.max(w * h * 3 / 2 + 4096);
        Ok(())
    }

    /// Sets the running transform's mean bitrate, which it applies from
    /// the next picture.
    pub fn set_bitrate(&mut self, bits_per_second: u32) -> Result<(), VideoError> {
        let api = self.api.as_ref().ok_or(VideoError::Unsupported)?;
        // SAFETY: a property set on the started transform.
        unsafe { api.SetValue(&CODECAPI_AVEncCommonMeanBitRate, &uint(bits_per_second)) }
            .map_err(failed)?;
        self.config.bitrate = bits_per_second;
        Ok(())
    }

    /// Keeps the rate for the pictures' durations: the transform's is its
    /// media types', which stay as it started.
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
        let sample = self.sample(picture, pts).map_err(failed)?;
        if key && let Some(api) = &self.api {
            // SAFETY: a parameter set on the started transform.
            let _ = unsafe { api.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &uint(1)) };
        }
        let deadline = Instant::now() + STALLED;
        if self.events.is_some() {
            while self.wanted == 0 {
                if !self.event()? {
                    if Instant::now() > deadline {
                        return Err(VideoError::Encode("the encoder takes no input".into()));
                    }
                    std::thread::sleep(POLL);
                }
            }
            // SAFETY: the input the transform asked for.
            unsafe { self.mft.ProcessInput(0, &sample, 0) }.map_err(failed)?;
            self.wanted -= 1;
            // Take what is out already.
            while self.event()? {}
            return Ok(());
        }
        loop {
            // SAFETY: a picture for the started transform.
            match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                Err(e) if e.code() == MF_E_NOTACCEPTING => {
                    // It holds output first.
                    while self.output()? {}
                    if Instant::now() > deadline {
                        return Err(VideoError::Encode("the encoder takes no input".into()));
                    }
                }
                Err(e) => return Err(failed(e)),
            }
        }
        while self.output()? {}
        Ok(())
    }

    /// `picture` as a sample of tight planes, at `pts`.
    fn sample(&mut self, picture: Picture<'_>, pts: Duration) -> windows::core::Result<IMFSample> {
        let (w, h) = (self.config.width as usize, self.config.height as usize);
        let bytes = if self.config.depth() == 10 { 2 } else { 1 };
        let row = w * bytes;
        let size = row * h * 3 / 2;
        // SAFETY: a new buffer of `size` bytes is filled while locked, its
        // planes each copied row by row within it.
        unsafe {
            let buffer = MFCreateMemoryBuffer(size as u32)?;
            let mut data = ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            let out = std::slice::from_raw_parts_mut(data, size);
            let (y, uv) = out.split_at_mut(row * h);
            match picture {
                Picture::Nv12(p) => {
                    for r in 0..h {
                        y[r * row..(r + 1) * row]
                            .copy_from_slice(&p.y[r * p.y_stride..r * p.y_stride + row]);
                    }
                    for r in 0..h / 2 {
                        uv[r * row..(r + 1) * row]
                            .copy_from_slice(&p.uv[r * p.uv_stride..r * p.uv_stride + row]);
                    }
                }
                Picture::Bgra { data, stride } => {
                    let (sy, suv) = &mut self.scratch;
                    bgra_to_nv12(data, stride, w, h, sy, suv);
                    y.copy_from_slice(sy);
                    uv.copy_from_slice(suv);
                }
            }
            buffer.Unlock()?;
            buffer.SetCurrentLength(size as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(hundred_ns(pts))?;
            sample.SetSampleDuration((10_000_000.0 / self.config.frame_rate).round() as i64)?;
            Ok(sample)
        }
    }

    /// Handles one of an asynchronous transform's events; `false` when it
    /// has none.
    fn event(&mut self) -> Result<bool, VideoError> {
        let Some(events) = &self.events else {
            return Ok(false);
        };
        // SAFETY: the transform's event queue, read without waiting.
        let event = match unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
            Ok(e) => e,
            Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(false),
            Err(e) => return Err(failed(e)),
        };
        // SAFETY: the event just taken.
        let (kind, status) = unsafe { (event.GetType(), event.GetStatus()) };
        if let Ok(status) = status {
            status.ok().map_err(failed)?;
        }
        match kind.map_err(failed)? as i32 {
            k if k == METransformNeedInput.0 => self.wanted += 1,
            k if k == METransformHaveOutput.0 => {
                self.output()?;
            }
            k if k == METransformDrainComplete.0 => self.drained = true,
            _ => {}
        }
        Ok(true)
    }

    /// Takes one coded picture out of the transform; `false` when it needs
    /// more input first.
    fn output(&mut self) -> Result<bool, VideoError> {
        loop {
            let ours = if self.provides {
                None
            } else {
                // SAFETY: an empty sample over a buffer the transform
                // fills.
                Some(unsafe {
                    let sample = MFCreateSample().map_err(failed)?;
                    let buffer = MFCreateMemoryBuffer(self.out_size).map_err(failed)?;
                    sample.AddBuffer(&buffer).map_err(failed)?;
                    sample
                })
            };
            let mut out = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(ours),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            // SAFETY: one output buffer for the transform's only stream;
            // its sample and events are taken back after, whatever came.
            let result = unsafe { self.mft.ProcessOutput(0, &mut out, &mut status) };
            let (sample, _events) = unsafe {
                (
                    ManuallyDrop::take(&mut out[0].pSample),
                    ManuallyDrop::take(&mut out[0].pEvents),
                )
            };
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        self.packet(&sample).map_err(failed)?;
                    }
                    return Ok(true);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    // The output's type changed: take the one it offers.
                    // SAFETY: the transform's own offered type, set back.
                    unsafe {
                        let offered = self.mft.GetOutputAvailableType(0, 0).map_err(failed)?;
                        self.mft.SetOutputType(0, &offered, 0).map_err(failed)?;
                    }
                    self.stream_info().map_err(failed)?;
                }
                Err(e) => return Err(failed(e)),
            }
        }
    }

    /// The coded picture in `sample` queued as a packet.
    fn packet(&mut self, sample: &IMFSample) -> windows::core::Result<()> {
        // SAFETY: the sample's bytes are read while its buffer is locked.
        let (bytes, pts, clean) = unsafe {
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            let bytes = std::slice::from_raw_parts(data, len as usize).to_vec();
            buffer.Unlock()?;
            let pts = sample.GetSampleTime().unwrap_or(0).max(0) as u64 * 100;
            let clean = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            (bytes, Duration::from_nanos(pts), clean)
        };
        let codec = self.config.codec;
        if codec == Codec::Av1 {
            self.temporal_unit(&bytes, pts, clean);
            return Ok(());
        }
        let units = nal::split_annex_b(&bytes);
        if let Some(sets) = nal::parameter_sets(codec, units.iter().copied()) {
            self.sets = Some(sets);
        }
        let data = nal::length_prefixed(
            units
                .iter()
                .copied()
                .filter(|u| !nal::is_parameter_set(codec, u)),
        );
        if !data.is_empty() {
            self.packets.push_back(Packet {
                data,
                pts,
                keyframe: clean || units.iter().any(|u| nal::is_key(codec, u)),
            });
        }
        Ok(())
    }

    /// The AV1 temporal unit `bytes` queued as a packet: its OBUs each with
    /// its size, the delimiter and padding left out; a keyframe's led by the
    /// sequence header, its own or the stream's.
    fn temporal_unit(&mut self, bytes: &[u8], pts: Duration, clean: bool) {
        let unit = obu::temporal_unit(bytes);
        match ParameterSets::from_obus(&unit) {
            Some(sets) => self.sets = Some(sets),
            None if self.sets.is_none() => self.sets = sequence_header(&self.mft, Codec::Av1),
            None => {}
        }
        // The unit behind the sequence header, as a keyframe goes out; its
        // frame type is read against that header.
        let mut led = self
            .sets
            .as_ref()
            .map(|s| s.sps.clone())
            .unwrap_or_default();
        let header = led.len();
        for o in obu::obus(&unit).filter(|o| o.kind != obu::SEQUENCE_HEADER) {
            obu::put(&mut led, &o);
        }
        if led.len() == header {
            // A sequence header alone: no picture.
            return;
        }
        let keyframe = clean || obu::is_key(&led);
        self.packets.push_back(Packet {
            data: if keyframe { led } else { unit },
            pts,
            keyframe,
        });
    }

    pub fn next_packet(&mut self) -> Result<Option<Packet>, VideoError> {
        while self.packets.is_empty() && self.event()? {}
        Ok(self.packets.pop_front())
    }

    pub fn wait_packet(&mut self, timeout: Duration) -> Result<Option<Packet>, VideoError> {
        let deadline = Instant::now() + timeout;
        while self.packets.is_empty() && self.events.is_some() {
            if !self.event()? {
                if Instant::now() >= deadline {
                    break;
                }
                std::thread::sleep(POLL);
            }
        }
        Ok(self.packets.pop_front())
    }

    pub fn parameter_sets(&self) -> Option<ParameterSets> {
        self.sets.clone()
    }

    /// Drains the transform of every picture it holds; it takes pictures
    /// again after.
    pub fn flush(&mut self) -> Result<(), VideoError> {
        // SAFETY: the end of the stream and a drain, told the started
        // transform.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0)
                .map_err(failed)?;
            self.mft
                .ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)
                .map_err(failed)?;
        }
        if self.events.is_some() {
            let deadline = Instant::now() + STALLED;
            self.drained = false;
            while !self.drained {
                if !self.event()? {
                    if Instant::now() > deadline {
                        return Err(VideoError::Encode("the encoder never drained".into()));
                    }
                    std::thread::sleep(POLL);
                }
            }
            // Asks made before the drain are void; it asks again once the
            // stream restarts.
            self.wanted = 0;
        } else {
            while self.output()? {}
        }
        // SAFETY: the drained transform's stream begun again.
        unsafe {
            self.mft
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
        }
        .map_err(failed)?;
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: the transform's streaming ends and its object is shut
        // down once, with no call after.
        unsafe {
            let _ = self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

fn coded_format(codec: Codec) -> GUID {
    match codec {
        Codec::Hevc => MFVideoFormat_HEVC,
        Codec::Av1 => MFVideoFormat_AV1,
        _ => MFVideoFormat_H264,
    }
}

/// A frame rate as the numerator and denominator Media Foundation packs.
fn rate(fps: f64) -> u64 {
    let (n, d) = if fps.fract() == 0.0 {
        (fps as u64, 1)
    } else {
        ((fps * 1000.0).round() as u64, 1000)
    };
    (n << 32) | d
}

/// What the stream and its pictures share: size, rate, scan, colour.
fn common(t: &IMFMediaType, c: &EncoderConfig) -> windows::core::Result<()> {
    let (primaries, transfer, matrix) = match c.transfer {
        Transfer::Sdr => (
            MFVideoPrimaries_BT709.0,
            MFVideoTransFunc_709.0,
            MFVideoTransferMatrix_BT709.0,
        ),
        Transfer::Pq => (
            MFVideoPrimaries_BT2020.0,
            MFVideoTransFunc_2084.0,
            MFVideoTransferMatrix_BT2020_10.0,
        ),
        Transfer::Hlg => (
            MFVideoPrimaries_BT2020.0,
            MFVideoTransFunc_HLG.0,
            MFVideoTransferMatrix_BT2020_10.0,
        ),
    };
    // SAFETY: attributes set on a media type this side made.
    unsafe {
        t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        t.SetUINT64(
            &MF_MT_FRAME_SIZE,
            (u64::from(c.width) << 32) | u64::from(c.height),
        )?;
        t.SetUINT64(&MF_MT_FRAME_RATE, rate(c.frame_rate))?;
        t.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)?;
        t.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries as u32)?;
        t.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer as u32)?;
        t.SetUINT32(&MF_MT_YUV_MATRIX, matrix as u32)?;
        t.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
    }
    Ok(())
}

/// The coded stream's type: codec, profile, bitrate. Where `plain`, the
/// profile is asked more plainly: Baseline for Constrained Baseline, none
/// for AV1.
fn output_type(c: &EncoderConfig, plain: bool) -> windows::core::Result<IMFMediaType> {
    let profile = match (c.codec, c.depth(), c.profile) {
        (Codec::Av1, _, _) if plain => None,
        (Codec::Av1, _, _) => Some(eAVEncAV1VProfile_Main_420_8.0),
        (Codec::Hevc, 10, _) => Some(eAVEncH265VProfile_Main_420_10.0),
        (Codec::Hevc, _, _) => Some(eAVEncH265VProfile_Main_420_8.0),
        (_, _, H264Profile::ConstrainedBaseline) if plain => Some(eAVEncH264VProfile_Base.0),
        (_, _, H264Profile::ConstrainedBaseline) => Some(eAVEncH264VProfile_ConstrainedBase.0),
        (_, _, H264Profile::Main) => Some(eAVEncH264VProfile_Main.0),
        (_, _, H264Profile::High) => Some(eAVEncH264VProfile_High.0),
    };
    // SAFETY: a new media type, filled in.
    unsafe {
        let t = MFCreateMediaType()?;
        common(&t, c)?;
        t.SetGUID(&MF_MT_SUBTYPE, &coded_format(c.codec))?;
        t.SetUINT32(&MF_MT_AVG_BITRATE, c.bitrate)?;
        if let Some(profile) = profile {
            t.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
        }
        Ok(t)
    }
}

/// The pictures' type: tight NV12, or P010 for 10 bits.
fn input_type(c: &EncoderConfig) -> windows::core::Result<IMFMediaType> {
    let ten = c.depth() == 10;
    // SAFETY: a new media type, filled in.
    unsafe {
        let t = MFCreateMediaType()?;
        common(&t, c)?;
        t.SetGUID(
            &MF_MT_SUBTYPE,
            if ten {
                &MFVideoFormat_P010
            } else {
                &MFVideoFormat_NV12
            },
        )?;
        t.SetUINT32(&MF_MT_DEFAULT_STRIDE, c.width * if ten { 2 } else { 1 })?;
        Ok(t)
    }
}

/// The parameter sets an encoder states in its output type, where it does:
/// NAL units behind start codes, or AV1's sequence header OBU, bare or in
/// an `av1C` record.
fn sequence_header(mft: &IMFTransform, codec: Codec) -> Option<ParameterSets> {
    // SAFETY: the blob is read into a buffer of the size the type gives.
    let blob = unsafe {
        let t = mft.GetOutputCurrentType(0).ok()?;
        let n = t.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER).ok()?;
        let mut blob = vec![0u8; n as usize];
        t.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)
            .ok()?;
        blob
    };
    if codec == Codec::Av1 {
        // The record's marker and version byte, then three more, before its
        // OBUs.
        return ParameterSets::from_obus(&blob).or_else(|| match blob.split_at_checked(4) {
            Some(([0x81, ..], obus)) => ParameterSets::from_obus(obus),
            _ => None,
        });
    }
    nal::parameter_sets(codec, nal::split_annex_b(&blob))
}

fn hundred_ns(t: Duration) -> i64 {
    (t.as_nanos() / 100).min(i64::MAX as u128) as i64
}

/// A `VT_UI4` variant.
fn uint(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: the variant's tag and its matching field, nothing owned.
    unsafe {
        let inner: &mut VARIANT_0_0 = &mut var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

/// A `VT_BOOL` variant, true.
fn boolean() -> VARIANT {
    let mut var = VARIANT::default();
    // SAFETY: the variant's tag and its matching field, nothing owned.
    unsafe {
        let inner: &mut VARIANT_0_0 = &mut var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = VARIANT_TRUE;
    }
    var
}

fn failed(e: windows::core::Error) -> VideoError {
    VideoError::Encode(format!("Media Foundation: {e}"))
}
