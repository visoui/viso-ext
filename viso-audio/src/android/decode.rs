//! Decoding on Android: the NDK's media extractor reading the bytes from an
//! in-memory file, and a media codec decoding its first audio track at the
//! track's own rate and channels, in 16-bit, the codecs' own: asked for
//! `f32`, some cut each block to the 16-bit size of their buffers. A codec
//! that gives `f32` anyway is read as such. It reads what the device's codecs do: MP3, AAC,
//! FLAC, Ogg Vorbis and Opus, and more.

use std::ffi::{CStr, c_char, c_int, c_void};
use std::ptr;
use std::sync::{Arc, OnceLock};

use crate::decode::Decode;
use crate::{Error, Result};

type Opaque = c_void;

#[repr(C)]
#[derive(Default)]
struct BufferInfo {
    offset: i32,
    size: i32,
    presentation_time_us: i64,
    flags: u32,
}

library! {
    /// The NDK media library's entry points, as used.
    struct Media in "libmediandk.so" {
        AMediaExtractor_new: fn() -> *mut Opaque;
        AMediaExtractor_delete: fn(*mut Opaque) -> c_int;
        AMediaExtractor_setDataSourceFd: fn(*mut Opaque, c_int, i64, i64) -> c_int;
        AMediaExtractor_getTrackCount: fn(*mut Opaque) -> usize;
        AMediaExtractor_getTrackFormat: fn(*mut Opaque, usize) -> *mut Opaque;
        AMediaExtractor_selectTrack: fn(*mut Opaque, usize) -> c_int;
        AMediaExtractor_readSampleData: fn(*mut Opaque, *mut u8, usize) -> isize;
        AMediaExtractor_getSampleTime: fn(*mut Opaque) -> i64;
        AMediaExtractor_advance: fn(*mut Opaque) -> bool;
        AMediaExtractor_seekTo: fn(*mut Opaque, i64, c_int) -> c_int;
        AMediaFormat_delete: fn(*mut Opaque) -> c_int;
        AMediaFormat_getString: fn(*mut Opaque, *const c_char, *mut *const c_char) -> bool;
        AMediaFormat_getInt32: fn(*mut Opaque, *const c_char, *mut i32) -> bool;
        AMediaFormat_getInt64: fn(*mut Opaque, *const c_char, *mut i64) -> bool;
        AMediaCodec_createDecoderByType: fn(*const c_char) -> *mut Opaque;
        AMediaCodec_configure: fn(*mut Opaque, *const Opaque, *mut Opaque, *mut Opaque, u32) -> c_int;
        AMediaCodec_start: fn(*mut Opaque) -> c_int;
        AMediaCodec_stop: fn(*mut Opaque) -> c_int;
        AMediaCodec_flush: fn(*mut Opaque) -> c_int;
        AMediaCodec_delete: fn(*mut Opaque) -> c_int;
        AMediaCodec_dequeueInputBuffer: fn(*mut Opaque, i64) -> isize;
        AMediaCodec_getInputBuffer: fn(*mut Opaque, usize, *mut usize) -> *mut u8;
        AMediaCodec_queueInputBuffer: fn(*mut Opaque, usize, isize, usize, u64, u32) -> c_int;
        AMediaCodec_dequeueOutputBuffer: fn(*mut Opaque, *mut BufferInfo, i64) -> isize;
        AMediaCodec_getOutputBuffer: fn(*mut Opaque, usize, *mut usize) -> *mut u8;
        AMediaCodec_getOutputFormat: fn(*mut Opaque) -> *mut Opaque;
        AMediaCodec_releaseOutputBuffer: fn(*mut Opaque, usize, bool) -> c_int;
    }
}

const FLAG_END_OF_STREAM: u32 = 4;
const OUTPUT_FORMAT_CHANGED: isize = -2;
const SEEK_PREVIOUS_SYNC: c_int = 0;
const ENCODING_PCM_16BIT: i32 = 2;
const ENCODING_PCM_FLOAT: i32 = 4;
/// How long the codec is waited on for a buffer, in microseconds.
const WAIT: i64 = 10_000;
/// How many waits for output the reader makes before giving up.
const PATIENCE: u32 = 1_000;

fn media() -> Option<&'static Media> {
    static MEDIA: OnceLock<Option<Media>> = OnceLock::new();
    MEDIA.get_or_init(Media::load).as_ref()
}

/// The bytes in a file of memory, for the extractor to read by its fd.
fn memory_file(bytes: &[u8]) -> Result<c_int> {
    // SAFETY: `memfd_create` with a static name and a flag; the fd is
    // written in full, rewound, and closed on failure.
    unsafe {
        let fd = libc::syscall(libc::SYS_memfd_create, c"viso-audio".as_ptr(), 1) as c_int;
        if fd < 0 {
            return Err(Error::Platform("no file of memory to decode from".into()));
        }
        let mut written = 0;
        while written < bytes.len() {
            let n = libc::write(fd, bytes[written..].as_ptr().cast(), bytes.len() - written);
            if n <= 0 {
                libc::close(fd);
                return Err(Error::Platform(
                    "the file of memory could not be written".into(),
                ));
            }
            written += n as usize;
        }
        libc::lseek(fd, 0, libc::SEEK_SET);
        Ok(fd)
    }
}

/// A file's sound, decoded by the device's codec.
pub(crate) struct Reader {
    media: &'static Media,
    fd: c_int,
    extractor: *mut Opaque,
    codec: *mut Opaque,
    channels: u16,
    sample_rate: u32,
    /// Whether the codec gives `f32`, else 16-bit.
    float: bool,
    frames: Option<u64>,
    /// Whether the extractor has handed over its last sample.
    fed: bool,
    ended: bool,
    /// Decoded and not yet read.
    left: Vec<f32>,
    taken: usize,
    /// Frames to drop after a seek, to reach the frame asked.
    skip: u64,
    /// The frame asked, at the start or after a seek, until the first
    /// output says where it starts.
    seeking: Option<u64>,
    /// When the first sample fed since then plays, in microseconds: the
    /// first output decodes it, whatever time the codec stamps it with.
    first_in: Option<i64>,
    /// The frame the next one read is, to end where the track ends rather
    /// than with the codec's padding.
    position: u64,
    /// The last sample fed, and whether it was fed again before the end:
    /// AAC codecs hold a block back, and give it only for the next.
    last_in: Vec<u8>,
    repeat_last: bool,
    repeated: bool,
}

// SAFETY: the extractor and the codec are used by one thread at a time,
// through `&mut self`, as the NDK allows from any thread.
unsafe impl Send for Reader {}

fn int(media: &Media, format: *mut Opaque, key: &CStr) -> Option<i32> {
    let mut value = 0;
    // SAFETY: a format the caller holds; the key is NUL-terminated.
    unsafe { (media.AMediaFormat_getInt32)(format, key.as_ptr(), &mut value) }.then_some(value)
}

pub(crate) fn decoder(bytes: Arc<[u8]>) -> Result<Box<dyn Decode>> {
    let media =
        media().ok_or_else(|| Error::Format("the NDK's media library is missing".into()))?;
    let fd = memory_file(&bytes)?;
    let mut reader = Reader {
        media,
        fd,
        extractor: ptr::null_mut(),
        codec: ptr::null_mut(),
        channels: 0,
        sample_rate: 0,
        float: false,
        frames: None,
        fed: false,
        ended: false,
        left: Vec::new(),
        taken: 0,
        skip: 0,
        seeking: Some(0),
        first_in: None,
        position: 0,
        last_in: Vec::new(),
        repeat_last: false,
        repeated: false,
    };
    // SAFETY: each object is checked before use and released by `Reader`'s
    // drop; formats read are deleted here.
    unsafe {
        reader.extractor = (media.AMediaExtractor_new)();
        if reader.extractor.is_null()
            || (media.AMediaExtractor_setDataSourceFd)(reader.extractor, fd, 0, bytes.len() as i64)
                != 0
        {
            return Err(Error::Format("the device does not read it".into()));
        }
        let mut chosen = None;
        for track in 0..(media.AMediaExtractor_getTrackCount)(reader.extractor) {
            let format = (media.AMediaExtractor_getTrackFormat)(reader.extractor, track);
            if format.is_null() {
                continue;
            }
            let mut mime = ptr::null();
            let audio = (media.AMediaFormat_getString)(format, c"mime".as_ptr(), &mut mime)
                && !mime.is_null()
                && CStr::from_ptr(mime).to_bytes().starts_with(b"audio/");
            if audio {
                chosen = Some((track, format, mime));
                break;
            }
            (media.AMediaFormat_delete)(format);
        }
        let Some((track, format, mime)) = chosen else {
            return Err(Error::Format("it holds no sound".into()));
        };
        let channels = int(media, format, c"channel-count").unwrap_or(0);
        let rate = int(media, format, c"sample-rate").unwrap_or(0);
        let mut duration = 0i64;
        if (media.AMediaFormat_getInt64)(format, c"durationUs".as_ptr(), &mut duration)
            && duration > 0
            && rate > 0
        {
            reader.frames = Some((duration as u128 * rate as u128 / 1_000_000) as u64);
        }
        (media.AMediaExtractor_selectTrack)(reader.extractor, track);
        reader.codec = (media.AMediaCodec_createDecoderByType)(mime);
        let configured = !reader.codec.is_null()
            && (media.AMediaCodec_configure)(
                reader.codec,
                format,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
            ) == 0;
        let mime = CStr::from_ptr(mime).to_string_lossy().into_owned();
        reader.repeat_last = mime == "audio/mp4a-latm";
        (media.AMediaFormat_delete)(format);
        if !configured {
            if !reader.codec.is_null() {
                (media.AMediaCodec_delete)(reader.codec);
                reader.codec = ptr::null_mut();
            }
            return Err(Error::Format(format!(
                "the device has no decoder for {mime}"
            )));
        }
        if (media.AMediaCodec_start)(reader.codec) != 0 {
            return Err(Error::Format(format!("the {mime} decoder did not start")));
        }
        reader.channels = channels.clamp(0, i32::from(u16::MAX)) as u16;
        reader.sample_rate = rate.max(0) as u32;
    }
    // The codec says what it gives with its first output.
    reader.decode()?;
    if reader.channels == 0 || reader.sample_rate == 0 {
        return Err(Error::Format("the decoder gave no rate or channels".into()));
    }
    Ok(Box::new(reader))
}

impl Reader {
    /// Takes the codec's output format.
    fn take_format(&mut self) {
        let media = self.media;
        // SAFETY: the reader's codec; the format is deleted after reading.
        unsafe {
            let format = (media.AMediaCodec_getOutputFormat)(self.codec);
            if format.is_null() {
                return;
            }
            if let Some(channels) = int(media, format, c"channel-count").filter(|&c| c > 0) {
                self.channels = channels.min(i32::from(u16::MAX)) as u16;
            }
            if let Some(rate) = int(media, format, c"sample-rate").filter(|&r| r > 0) {
                self.sample_rate = rate as u32;
            }
            self.float = int(media, format, c"pcm-encoding").unwrap_or(ENCODING_PCM_16BIT)
                == ENCODING_PCM_FLOAT;
            (media.AMediaFormat_delete)(format);
        }
    }

    /// Feeds the codec and takes what it decodes into `left`, until some
    /// is there or the sound ended.
    fn decode(&mut self) -> Result<()> {
        let media = self.media;
        let mut waits = 0;
        while self.taken >= self.left.len() && !self.ended {
            // SAFETY: the reader's extractor and codec; an input buffer is
            // written within the size the codec gives, an output buffer
            // read within its info, each handed back once.
            unsafe {
                if !self.fed {
                    let index = (media.AMediaCodec_dequeueInputBuffer)(self.codec, 0);
                    if index >= 0 {
                        let index = index as usize;
                        let mut size = 0;
                        let buffer =
                            (media.AMediaCodec_getInputBuffer)(self.codec, index, &mut size);
                        let read = if buffer.is_null() {
                            -1
                        } else {
                            (media.AMediaExtractor_readSampleData)(self.extractor, buffer, size)
                        };
                        if read < 0
                            && self.repeat_last
                            && !self.repeated
                            && !self.last_in.is_empty()
                            && self.last_in.len() <= size
                        {
                            // Pushes the held block out; what it decodes to
                            // is past the track's end, and dropped.
                            ptr::copy_nonoverlapping(
                                self.last_in.as_ptr(),
                                buffer,
                                self.last_in.len(),
                            );
                            (media.AMediaCodec_queueInputBuffer)(
                                self.codec,
                                index,
                                0,
                                self.last_in.len(),
                                0,
                                0,
                            );
                            self.repeated = true;
                        } else if read < 0 {
                            (media.AMediaCodec_queueInputBuffer)(
                                self.codec,
                                index,
                                0,
                                0,
                                0,
                                FLAG_END_OF_STREAM,
                            );
                            self.fed = true;
                        } else {
                            let time = (media.AMediaExtractor_getSampleTime)(self.extractor);
                            self.first_in.get_or_insert(time);
                            if self.repeat_last {
                                self.last_in.clear();
                                self.last_in.extend_from_slice(std::slice::from_raw_parts(
                                    buffer,
                                    read as usize,
                                ));
                            }
                            (media.AMediaCodec_queueInputBuffer)(
                                self.codec,
                                index,
                                0,
                                read as usize,
                                time.max(0) as u64,
                                0,
                            );
                            (media.AMediaExtractor_advance)(self.extractor);
                        }
                    }
                }
                let mut info = BufferInfo::default();
                let index = (media.AMediaCodec_dequeueOutputBuffer)(self.codec, &mut info, WAIT);
                if index == OUTPUT_FORMAT_CHANGED {
                    self.take_format();
                    continue;
                }
                if index < 0 {
                    waits += 1;
                    if waits > PATIENCE {
                        return Err(Error::Format("the decoder stopped giving sound".into()));
                    }
                    continue;
                }
                waits = 0;
                let index = index as usize;
                let mut size = 0;
                let buffer = (media.AMediaCodec_getOutputBuffer)(self.codec, index, &mut size);
                if !buffer.is_null() && info.size > 0 {
                    let start = info.offset.max(0) as usize;
                    let end = (start + info.size as usize).min(size);
                    let bytes = std::slice::from_raw_parts(buffer.add(start), end - start);
                    self.left.clear();
                    self.taken = 0;
                    if self.float {
                        self.left
                            .extend(bytes.as_chunks().0.iter().map(|&b| f32::from_ne_bytes(b)));
                    } else {
                        self.left.extend(
                            bytes
                                .as_chunks()
                                .0
                                .iter()
                                .map(|&b| f32::from(i16::from_ne_bytes(b)) / 32_768.0),
                        );
                    }
                    if let Some(target) = self.seeking.take() {
                        self.landed(target);
                    }
                }
                (media.AMediaCodec_releaseOutputBuffer)(self.codec, index, false);
                if info.flags & FLAG_END_OF_STREAM != 0 {
                    self.ended = true;
                }
            }
        }
        Ok(())
    }
}

impl Reader {
    /// Where the first output since the start or a seek to `target`
    /// starts, and so what is dropped to reach `target`: at the start, the
    /// codec's priming, which the track times before 0.
    fn landed(&mut self, target: u64) {
        let us = i128::from(self.first_in.unwrap_or(0));
        let rate = i128::from(self.sample_rate);
        let start = (us * rate + us.signum() * 500_000) / 1_000_000;
        let target = i128::from(target);
        self.skip = (target - start).max(0) as u64;
        self.position = target.max(start).max(0) as u64;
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
            // Past the track's end, the codec's padding.
            let left = self
                .frames
                .map_or(u64::MAX, |n| n.saturating_sub(self.position));
            if left == 0 {
                return Ok(0);
            }
            if self.taken < self.left.len() {
                let skip = usize::try_from(self.skip)
                    .unwrap_or(usize::MAX)
                    .min((self.left.len() - self.taken) / channels);
                self.skip -= skip as u64;
                self.taken += skip * channels;
                let n = ((self.left.len() - self.taken) / channels)
                    .min(frames)
                    .min(usize::try_from(left).unwrap_or(usize::MAX));
                if n > 0 {
                    out.extend_from_slice(&self.left[self.taken..self.taken + n * channels]);
                    self.taken += n * channels;
                    self.position += n as u64;
                    return Ok(n);
                }
                self.taken = self.left.len();
            }
            if self.ended {
                return Ok(0);
            }
            self.decode()?;
        }
    }

    fn seek(&mut self, frame: u64) -> Result<()> {
        let media = self.media;
        let us = (u128::from(frame) * 1_000_000 / u128::from(self.sample_rate)) as i64;
        // SAFETY: the reader's extractor and codec; flushing hands back
        // every buffer the codec held.
        unsafe {
            (media.AMediaExtractor_seekTo)(self.extractor, us, SEEK_PREVIOUS_SYNC);
            (media.AMediaCodec_flush)(self.codec);
        }
        self.fed = false;
        self.ended = false;
        self.left.clear();
        self.taken = 0;
        self.skip = 0;
        self.seeking = Some(frame);
        self.first_in = None;
        self.position = frame;
        self.repeated = false;
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        let media = self.media;
        // SAFETY: each is released once, the codec stopped first, and the
        // file closed after the extractor reading it.
        unsafe {
            if !self.codec.is_null() {
                (media.AMediaCodec_stop)(self.codec);
                (media.AMediaCodec_delete)(self.codec);
            }
            if !self.extractor.is_null() {
                (media.AMediaExtractor_delete)(self.extractor);
            }
            libc::close(self.fd);
        }
    }
}
