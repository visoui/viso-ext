//! Decoding and encoding on Windows. A Media Foundation source reader over
//! the bytes in memory converts its first audio stream to `f32` interleaved
//! at the stream's own rate and channels: it reads what Windows' codecs do,
//! MP3, AAC in MP4 or ADTS, FLAC, ALAC, WMA. A sink writer encodes 16-bit
//! samples to AAC in an MPEG-4 file.
//!
//! COM is joined, in its multithreaded apartment, around each use of the
//! reader, so it reads from whichever thread it is on.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use windows::Win32::Media::MediaFoundation::{
    IMFSinkWriter, IMFSourceReader, MF_BYTESTREAM_CONTENT_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_PD_DURATION,
    MF_SOURCE_READER_ALL_STREAMS, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_MEDIASOURCE, MF_SOURCE_READERF_ENDOFSTREAM, MF_TRANSCODE_CONTAINERTYPE,
    MF_VERSION, MFAudioFormat_AAC, MFAudioFormat_Float, MFAudioFormat_PCM, MFCreateAttributes,
    MFCreateMFByteStreamOnStream, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFCreateSinkWriterFromURL, MFCreateSourceReaderFromByteStream, MFMediaType_Audio,
    MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFTranscodeContainerType_MPEG4,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::SHCreateMemStream;
use windows::core::{GUID, HSTRING, Interface};

use crate::decode::Decode;
use crate::{Error, Result};

const FIRST_AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;

fn failed(what: &str) -> impl Fn(windows::core::Error) -> Error + '_ {
    move |e| Error::Format(format!("{what}: {e}"))
}

/// This thread in COM's multithreaded apartment while held.
struct Apartment(bool);

impl Apartment {
    fn join() -> Apartment {
        // SAFETY: balanced by the drop where it succeeded; a thread already
        // in another apartment keeps it, and is not left.
        Apartment(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the join.
            unsafe { CoUninitialize() };
        }
    }
}

/// The content type the bytes look to be, for the formats Media Foundation
/// does not tell by their start alone.
fn content_type(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [b'I', b'D', b'3', ..] => Some("audio/mpeg"),
        [0xFF, second, ..] if second & 0xF6 == 0xF0 => Some("audio/aac"),
        [0xFF, second, ..] if second & 0xE0 == 0xE0 => Some("audio/mpeg"),
        [b'f', b'L', b'a', b'C', ..] => Some("audio/flac"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => Some("audio/mp4"),
        _ => None,
    }
}

/// A file's sound, read through Media Foundation.
pub(crate) struct Reader {
    /// Released before Media Foundation is shut down.
    reader: ManuallyDrop<IMFSourceReader>,
    channels: u16,
    sample_rate: u32,
    frames: Option<u64>,
    ended: bool,
    /// Decoded and not yet read.
    left: Vec<f32>,
    taken: usize,
    /// Frames to drop after a seek, to reach the frame asked.
    skip: u64,
    /// The frame a seek asked for, until the first sample after it says
    /// where it starts.
    seeking: Option<u64>,
}

// SAFETY: the source reader is free-threaded, used by one thread at a time
// through `&mut self`, each inside the multithreaded apartment.
unsafe impl Send for Reader {}

pub(crate) fn decoder(bytes: Arc<[u8]>) -> Result<Box<dyn Decode>> {
    let _apartment = Apartment::join();
    // SAFETY: Media Foundation is started for the reader, and shut down
    // as it goes; each call is made with the interfaces it documents.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(failed("starting Media Foundation"))?;
        let made = (|| {
            let stream = SHCreateMemStream(Some(&bytes))
                .ok_or_else(|| Error::Platform("no stream over the bytes".into()))?;
            let bytes_stream =
                MFCreateMFByteStreamOnStream(&stream).map_err(failed("reading the bytes"))?;
            if let Some(kind) = content_type(&bytes)
                && let Ok(attributes) =
                    bytes_stream.cast::<windows::Win32::Media::MediaFoundation::IMFAttributes>()
            {
                let _ = attributes.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(kind));
            }
            let reader = MFCreateSourceReaderFromByteStream(&bytes_stream, None)
                .map_err(failed("Media Foundation does not read it"))?;
            let _ = reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false);
            reader
                .SetStreamSelection(FIRST_AUDIO, true)
                .map_err(failed("it holds no sound"))?;
            let wanted = MFCreateMediaType().map_err(failed("making a media type"))?;
            wanted
                .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(failed("making a media type"))?;
            wanted
                .SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float)
                .map_err(failed("making a media type"))?;
            reader
                .SetCurrentMediaType(FIRST_AUDIO, None, &wanted)
                .map_err(failed("decoding it to samples"))?;
            let current = reader
                .GetCurrentMediaType(FIRST_AUDIO)
                .map_err(failed("reading its format"))?;
            let channels = current
                .GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)
                .map_err(failed("reading its channels"))?;
            let rate = current
                .GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)
                .map_err(failed("reading its rate"))?;
            if channels == 0 || rate == 0 {
                return Err(Error::Format("it has no channels or no rate".into()));
            }
            let frames = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|duration| u64::try_from(&duration).ok())
                .map(|hundreds| (u128::from(hundreds) * u128::from(rate) / 10_000_000) as u64);
            Ok(Reader {
                reader: ManuallyDrop::new(reader),
                channels: channels.min(u32::from(u16::MAX)) as u16,
                sample_rate: rate,
                frames,
                ended: false,
                left: Vec::new(),
                taken: 0,
                skip: 0,
                seeking: None,
            })
        })();
        if made.is_err() {
            let _ = MFShutdown();
        }
        Ok(Box::new(made?))
    }
}

impl Reader {
    /// Reads the next sample into `left`; whether there was one.
    fn next(&mut self) -> Result<bool> {
        let _apartment = Apartment::join();
        let mut flags = 0;
        let mut time = 0i64;
        let mut sample = None;
        // SAFETY: the reader's own stream; the sample's buffer is read
        // between its lock and unlock, within the length it gives.
        unsafe {
            self.reader
                .ReadSample(
                    FIRST_AUDIO,
                    0,
                    None,
                    Some(&mut flags),
                    Some(&mut time),
                    Some(&mut sample),
                )
                .map_err(failed("decoding it"))?;
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                self.ended = true;
            }
            let Some(sample) = sample else {
                return Ok(false);
            };
            let buffer = sample
                .ConvertToContiguousBuffer()
                .map_err(failed("reading a block"))?;
            let mut data = std::ptr::null_mut();
            let mut length = 0;
            buffer
                .Lock(&mut data, None, Some(&mut length))
                .map_err(failed("reading a block"))?;
            self.left.clear();
            self.taken = 0;
            if !data.is_null() {
                self.left.extend_from_slice(std::slice::from_raw_parts(
                    data.cast::<f32>(),
                    length as usize / 4,
                ));
            }
            let _ = buffer.Unlock();
        }
        if let Some(target) = self.seeking.take() {
            let at =
                (u128::from(time.max(0) as u64) * u128::from(self.sample_rate) / 10_000_000) as u64;
            self.skip = target.saturating_sub(at);
        }
        Ok(true)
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
        let channels = usize::from(self.channels);
        loop {
            if self.taken < self.left.len() {
                let skip = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min((self.left.len() - self.taken) / channels);
                self.skip -= skip as u64;
                self.taken += skip * channels;
                let n = ((self.left.len() - self.taken) / channels).min(frames);
                if n > 0 {
                    out.extend_from_slice(&self.left[self.taken..self.taken + n * channels]);
                    self.taken += n * channels;
                    return Ok(n);
                }
                self.taken = self.left.len();
            }
            if self.ended {
                return Ok(0);
            }
            if !self.next()? && self.ended {
                return Ok(0);
            }
        }
    }

    fn seek(&mut self, frame: u64) -> Result<()> {
        let _apartment = Apartment::join();
        let at = (u128::from(frame) * 10_000_000 / u128::from(self.sample_rate)) as i64;
        // SAFETY: a position in 100 ns units, as the null time format asks.
        unsafe {
            self.reader
                .SetCurrentPosition(&GUID::zeroed(), &PROPVARIANT::from(at))
                .map_err(failed("seeking in it"))?;
        }
        self.ended = false;
        self.left.clear();
        self.taken = 0;
        self.skip = 0;
        self.seeking = Some(frame);
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let _apartment = Apartment::join();
        // SAFETY: the reader is released once, then Media Foundation shut
        // down, balancing the start in `decoder`.
        unsafe {
            ManuallyDrop::drop(&mut self.reader);
            let _ = MFShutdown();
        }
    }
}

/// The bytes a second Media Foundation's AAC encoder writes, one of which
/// it takes: 96, 128, 160 and 192 kbps.
const AAC_BYTES_PER_SECOND: [u32; 4] = [12_000, 16_000, 20_000, 24_000];

/// AAC written into an MPEG-4 file by Media Foundation's sink writer.
pub(crate) struct Writer {
    /// Released before Media Foundation is shut down.
    writer: ManuallyDrop<IMFSinkWriter>,
    stream: u32,
    channels: u16,
    sample_rate: u32,
    /// Frames written, for the next sample's time.
    written: u64,
    bytes: Vec<u8>,
    finished: bool,
}

// SAFETY: the sink writer is free-threaded, used by one thread at a time
// through `&mut self`, each inside the multithreaded apartment.
unsafe impl Send for Writer {}

fn written(what: &str) -> impl Fn(windows::core::Error) -> Error + '_ {
    move |e| Error::File(format!("{what}: {e}"))
}

pub(crate) fn encoder(
    path: &std::path::Path,
    format: crate::Format,
    bitrate: u32,
) -> Result<Box<dyn crate::encode::Encode>> {
    let _apartment = Apartment::join();
    let channels = u32::from(format.channels.max(1));
    let rate = format.sample_rate;
    let bytes_per_second = *AAC_BYTES_PER_SECOND
        .iter()
        .min_by_key(|b| b.abs_diff(bitrate / 8))
        .unwrap_or(&16_000);
    // SAFETY: Media Foundation is started for the writer, and shut down as
    // it goes; each call is made with the interfaces it documents.
    unsafe {
        MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET).map_err(written("starting Media Foundation"))?;
        let made = (|| {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1).map_err(written("making attributes"))?;
            let attributes = attributes.ok_or_else(|| Error::File("no attributes".into()))?;
            // An MPEG-4 file whatever the path's extension.
            attributes
                .SetGUID(&MF_TRANSCODE_CONTAINERTYPE, &MFTranscodeContainerType_MPEG4)
                .map_err(written("choosing MPEG-4"))?;
            let writer =
                MFCreateSinkWriterFromURL(&HSTRING::from(path.as_os_str()), None, &attributes)
                    .map_err(written(&format!("creating {}", path.display())))?;
            let aac = MFCreateMediaType().map_err(written("making a media type"))?;
            aac.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(written("making a media type"))?;
            aac.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)
                .map_err(written("making a media type"))?;
            aac.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
                .map_err(written("making a media type"))?;
            aac.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
                .map_err(written("making a media type"))?;
            aac.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(written("making a media type"))?;
            aac.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes_per_second)
                .map_err(written("making a media type"))?;
            let stream = writer
                .AddStream(&aac)
                .map_err(written("AAC at this rate and channels"))?;
            let pcm = MFCreateMediaType().map_err(written("making a media type"))?;
            pcm.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                .map_err(written("making a media type"))?;
            pcm.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)
                .map_err(written("making a media type"))?;
            pcm.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)
                .map_err(written("making a media type"))?;
            pcm.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)
                .map_err(written("making a media type"))?;
            pcm.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)
                .map_err(written("making a media type"))?;
            pcm.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 2 * channels)
                .map_err(written("making a media type"))?;
            pcm.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 2 * channels * rate)
                .map_err(written("making a media type"))?;
            writer
                .SetInputMediaType(stream, &pcm, None)
                .map_err(written("encoding from 16-bit samples"))?;
            writer
                .BeginWriting()
                .map_err(written("starting to write"))?;
            Ok(Writer {
                writer: ManuallyDrop::new(writer),
                stream,
                channels: format.channels.max(1),
                sample_rate: rate.max(1),
                written: 0,
                bytes: Vec::new(),
                finished: false,
            })
        })();
        if made.is_err() {
            let _ = MFShutdown();
        }
        Ok(Box::new(made?))
    }
}

impl crate::encode::Encode for Writer {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        let frames = (samples.len() / usize::from(self.channels)) as u64;
        if frames == 0 {
            return Ok(());
        }
        self.bytes.clear();
        for &sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            self.bytes.extend_from_slice(&value.to_le_bytes());
        }
        let rate = u128::from(self.sample_rate);
        let time = |frames: u64| (u128::from(frames) * 10_000_000 / rate) as i64;
        let _apartment = Apartment::join();
        // SAFETY: the buffer is written within its length while locked; the
        // sample holding it is handed to the writer's own stream.
        unsafe {
            let length = self.bytes.len() as u32;
            let buffer = MFCreateMemoryBuffer(length).map_err(written("making a buffer"))?;
            let mut data = std::ptr::null_mut();
            buffer
                .Lock(&mut data, None, None)
                .map_err(written("filling a buffer"))?;
            std::ptr::copy_nonoverlapping(self.bytes.as_ptr(), data, self.bytes.len());
            let _ = buffer.Unlock();
            buffer
                .SetCurrentLength(length)
                .map_err(written("filling a buffer"))?;
            let sample = MFCreateSample().map_err(written("making a sample"))?;
            sample
                .AddBuffer(&buffer)
                .map_err(written("making a sample"))?;
            let start = time(self.written);
            sample
                .SetSampleTime(start)
                .map_err(written("making a sample"))?;
            sample
                .SetSampleDuration(time(self.written + frames) - start)
                .map_err(written("making a sample"))?;
            self.writer
                .WriteSample(self.stream, &sample)
                .map_err(written("writing"))?;
        }
        self.written += frames;
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Option<Vec<u8>>> {
        let _apartment = Apartment::join();
        self.finished = true;
        // SAFETY: finalizing writes the rest and the file's index, once.
        unsafe { self.writer.Finalize() }.map_err(written("finishing"))?;
        Ok(None)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _apartment = Apartment::join();
        // SAFETY: a writer not finished is finalized, so its file is whole;
        // it is released once, then Media Foundation shut down, balancing
        // the start in `encoder`.
        unsafe {
            if !self.finished {
                let _ = self.writer.Finalize();
            }
            ManuallyDrop::drop(&mut self.writer);
            let _ = MFShutdown();
        }
    }
}
