//! Encoding on Android: the device's AAC encoder, fed 16-bit samples as
//! they come, its output written into an MPEG-4 file by the NDK's muxer.

use std::ffi::{CString, c_char, c_int, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::OnceLock;

use crate::encode::Encode;
use crate::{Error, Format, Result};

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
    /// The NDK media library's entry points for encoding, as used.
    struct Media in "libmediandk.so" {
        AMediaFormat_new: fn() -> *mut Opaque;
        AMediaFormat_delete: fn(*mut Opaque) -> c_int;
        AMediaFormat_setString: fn(*mut Opaque, *const c_char, *const c_char);
        AMediaFormat_setInt32: fn(*mut Opaque, *const c_char, i32);
        AMediaCodec_createEncoderByType: fn(*const c_char) -> *mut Opaque;
        AMediaCodec_configure: fn(*mut Opaque, *const Opaque, *mut Opaque, *mut Opaque, u32) -> c_int;
        AMediaCodec_start: fn(*mut Opaque) -> c_int;
        AMediaCodec_stop: fn(*mut Opaque) -> c_int;
        AMediaCodec_delete: fn(*mut Opaque) -> c_int;
        AMediaCodec_dequeueInputBuffer: fn(*mut Opaque, i64) -> isize;
        AMediaCodec_getInputBuffer: fn(*mut Opaque, usize, *mut usize) -> *mut u8;
        AMediaCodec_queueInputBuffer: fn(*mut Opaque, usize, isize, usize, u64, u32) -> c_int;
        AMediaCodec_dequeueOutputBuffer: fn(*mut Opaque, *mut BufferInfo, i64) -> isize;
        AMediaCodec_getOutputBuffer: fn(*mut Opaque, usize, *mut usize) -> *mut u8;
        AMediaCodec_getOutputFormat: fn(*mut Opaque) -> *mut Opaque;
        AMediaCodec_releaseOutputBuffer: fn(*mut Opaque, usize, bool) -> c_int;
        AMediaMuxer_new: fn(c_int, c_int) -> *mut Opaque;
        AMediaMuxer_delete: fn(*mut Opaque) -> c_int;
        AMediaMuxer_addTrack: fn(*mut Opaque, *const Opaque) -> isize;
        AMediaMuxer_start: fn(*mut Opaque) -> c_int;
        AMediaMuxer_stop: fn(*mut Opaque) -> c_int;
        AMediaMuxer_writeSampleData: fn(*mut Opaque, usize, *const u8, *const BufferInfo) -> c_int;
    }
}

const AAC: &std::ffi::CStr = c"audio/mp4a-latm";
const CONFIGURE_ENCODE: u32 = 1;
const OUTPUT_MPEG_4: c_int = 0;
const FLAG_CODEC_CONFIG: u32 = 2;
const FLAG_END_OF_STREAM: u32 = 4;
const OUTPUT_FORMAT_CHANGED: isize = -2;
const AAC_LC: i32 = 2;
/// How long the codec is waited on for a buffer, in microseconds.
const WAIT: i64 = 10_000;
/// How many waits the encoder makes for the codec before giving up.
const PATIENCE: u32 = 500;

fn media() -> Option<&'static Media> {
    static MEDIA: OnceLock<Option<Media>> = OnceLock::new();
    MEDIA.get_or_init(Media::load).as_ref()
}

/// AAC written into a file by the device's encoder and muxer.
pub(crate) struct Writer {
    media: &'static Media,
    fd: c_int,
    codec: *mut Opaque,
    muxer: *mut Opaque,
    /// The muxer's track, once the codec said its format.
    track: Option<usize>,
    channels: u16,
    sample_rate: u32,
    /// Frames fed, for the next input's time.
    fed: u64,
    /// Converted and not yet fed.
    pending: Vec<u8>,
    taken: usize,
}

// SAFETY: the codec and muxer are used by one thread at a time, through
// `&mut self`, as the NDK allows from any thread.
unsafe impl Send for Writer {}

pub(crate) fn encoder(path: &Path, format: Format, bitrate: u32) -> Result<Box<dyn Encode>> {
    let media = media().ok_or_else(|| Error::File("the NDK's media library is missing".into()))?;
    let name = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| Error::File("the path holds a NUL".into()))?;
    // SAFETY: a NUL-terminated path; the fd is owned by the writer.
    let fd = unsafe {
        libc::open(
            name.as_ptr(),
            libc::O_CREAT | libc::O_TRUNC | libc::O_RDWR | libc::O_CLOEXEC,
            0o644,
        )
    };
    if fd < 0 {
        let error = std::io::Error::last_os_error();
        return Err(Error::File(format!("{}: {error}", path.display())));
    }
    let mut writer = Writer {
        media,
        fd,
        codec: ptr::null_mut(),
        muxer: ptr::null_mut(),
        track: None,
        channels: format.channels.max(1),
        sample_rate: format.sample_rate,
        fed: 0,
        pending: Vec::new(),
        taken: 0,
    };
    // SAFETY: each object is checked before use and released by the
    // writer's drop; the format is deleted once configured.
    unsafe {
        let wanted = (media.AMediaFormat_new)();
        if wanted.is_null() {
            return Err(Error::File("no media format".into()));
        }
        (media.AMediaFormat_setString)(wanted, c"mime".as_ptr(), AAC.as_ptr());
        (media.AMediaFormat_setInt32)(wanted, c"sample-rate".as_ptr(), format.sample_rate as i32);
        (media.AMediaFormat_setInt32)(
            wanted,
            c"channel-count".as_ptr(),
            i32::from(writer.channels),
        );
        (media.AMediaFormat_setInt32)(
            wanted,
            c"bitrate".as_ptr(),
            bitrate.min(i32::MAX as u32) as i32,
        );
        (media.AMediaFormat_setInt32)(wanted, c"aac-profile".as_ptr(), AAC_LC);
        writer.codec = (media.AMediaCodec_createEncoderByType)(AAC.as_ptr());
        let configured = !writer.codec.is_null()
            && (media.AMediaCodec_configure)(
                writer.codec,
                wanted,
                ptr::null_mut(),
                ptr::null_mut(),
                CONFIGURE_ENCODE,
            ) == 0;
        (media.AMediaFormat_delete)(wanted);
        if !configured {
            if !writer.codec.is_null() {
                (media.AMediaCodec_delete)(writer.codec);
                writer.codec = ptr::null_mut();
            }
            return Err(Error::File(format!(
                "the device has no AAC encoder for {} Hz in {} channels",
                format.sample_rate, writer.channels
            )));
        }
        if (media.AMediaCodec_start)(writer.codec) != 0 {
            (media.AMediaCodec_delete)(writer.codec);
            writer.codec = ptr::null_mut();
            return Err(Error::File("the AAC encoder did not start".into()));
        }
        writer.muxer = (media.AMediaMuxer_new)(fd, OUTPUT_MPEG_4);
        if writer.muxer.is_null() {
            return Err(Error::File("no MPEG-4 muxer".into()));
        }
    }
    Ok(Box::new(writer))
}

impl Writer {
    /// Feeds what is pending, then the end if `end`, taking what the codec
    /// gives meanwhile.
    fn feed(&mut self, end: bool) -> Result<()> {
        let media = self.media;
        let frame = 2 * usize::from(self.channels);
        let mut waits = 0;
        while self.taken < self.pending.len() || end {
            // SAFETY: the writer's codec; an input buffer is written within
            // the size the codec gives.
            let fed = unsafe {
                let index = (media.AMediaCodec_dequeueInputBuffer)(self.codec, WAIT);
                if index < 0 {
                    false
                } else {
                    let index = index as usize;
                    let mut size = 0;
                    let buffer = (media.AMediaCodec_getInputBuffer)(self.codec, index, &mut size);
                    let left = self.pending.len() - self.taken;
                    let n = if buffer.is_null() {
                        0
                    } else {
                        left.min(size) / frame * frame
                    };
                    if n > 0 {
                        ptr::copy_nonoverlapping(self.pending.as_ptr().add(self.taken), buffer, n);
                    }
                    let time = self.fed * 1_000_000 / u64::from(self.sample_rate.max(1));
                    let last = end && n == left;
                    let flags = if last { FLAG_END_OF_STREAM } else { 0 };
                    (media.AMediaCodec_queueInputBuffer)(self.codec, index, 0, n, time, flags);
                    self.taken += n;
                    self.fed += (n / frame) as u64;
                    if last {
                        return self.drain(true);
                    }
                    true
                }
            };
            if fed {
                waits = 0;
            } else {
                waits += 1;
                if waits > PATIENCE {
                    return Err(Error::File("the AAC encoder stopped taking samples".into()));
                }
            }
            self.drain(false)?;
        }
        self.pending.clear();
        self.taken = 0;
        Ok(())
    }

    /// Writes what the codec has encoded into the muxer, and with `end`
    /// waits for all of it.
    fn drain(&mut self, end: bool) -> Result<()> {
        let media = self.media;
        let mut waits = 0;
        loop {
            let mut info = BufferInfo::default();
            // SAFETY: the writer's codec and muxer; an output buffer is read
            // within its info and handed back once.
            unsafe {
                let wait = if end { WAIT } else { 0 };
                let index = (media.AMediaCodec_dequeueOutputBuffer)(self.codec, &mut info, wait);
                if index == OUTPUT_FORMAT_CHANGED {
                    let format = (media.AMediaCodec_getOutputFormat)(self.codec);
                    if format.is_null() {
                        return Err(Error::File("the AAC encoder gave no format".into()));
                    }
                    let track = (media.AMediaMuxer_addTrack)(self.muxer, format);
                    (media.AMediaFormat_delete)(format);
                    if track < 0 || (media.AMediaMuxer_start)(self.muxer) != 0 {
                        return Err(Error::File("the muxer took no AAC track".into()));
                    }
                    self.track = Some(track as usize);
                    continue;
                }
                if index < 0 {
                    if !end {
                        return Ok(());
                    }
                    waits += 1;
                    if waits > PATIENCE {
                        return Err(Error::File("the AAC encoder did not finish".into()));
                    }
                    continue;
                }
                waits = 0;
                let index = index as usize;
                let mut size = 0;
                let buffer = (media.AMediaCodec_getOutputBuffer)(self.codec, index, &mut size);
                let config = info.flags & FLAG_CODEC_CONFIG != 0;
                if let Some(track) = self.track
                    && !buffer.is_null()
                    && !config
                    && info.size > 0
                {
                    let data = buffer.add(info.offset.max(0) as usize);
                    let mut sample = BufferInfo {
                        offset: 0,
                        flags: info.flags & !FLAG_END_OF_STREAM,
                        ..info
                    };
                    sample.size = sample.size.min((size - info.offset.max(0) as usize) as i32);
                    (media.AMediaMuxer_writeSampleData)(self.muxer, track, data, &sample);
                }
                (media.AMediaCodec_releaseOutputBuffer)(self.codec, index, false);
                if info.flags & FLAG_END_OF_STREAM != 0 {
                    return Ok(());
                }
            }
        }
    }
}

impl Encode for Writer {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        self.pending.clear();
        self.taken = 0;
        self.pending.reserve(samples.len() * 2);
        for &sample in samples {
            let value = (sample.clamp(-1.0, 1.0) * 32_767.0).round() as i16;
            self.pending.extend_from_slice(&value.to_ne_bytes());
        }
        self.feed(false)
    }

    fn finish(mut self: Box<Self>) -> Result<Option<Vec<u8>>> {
        self.pending.clear();
        self.taken = 0;
        self.feed(true)?;
        let media = self.media;
        // SAFETY: the muxer is stopped once, after its last sample, which
        // writes the file's index.
        let stopped = unsafe { self.track.is_some() && (media.AMediaMuxer_stop)(self.muxer) == 0 };
        if !stopped {
            return Err(Error::File("the MPEG-4 file could not be finished".into()));
        }
        self.track = None;
        Ok(None)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let media = self.media;
        // SAFETY: each is released once: the muxer, stopped if it started
        // and was not finished, then the codec, then the file.
        unsafe {
            if !self.muxer.is_null() {
                if self.track.is_some() {
                    (media.AMediaMuxer_stop)(self.muxer);
                }
                (media.AMediaMuxer_delete)(self.muxer);
            }
            if !self.codec.is_null() {
                (media.AMediaCodec_stop)(self.codec);
                (media.AMediaCodec_delete)(self.codec);
            }
            libc::close(self.fd);
        }
    }
}
