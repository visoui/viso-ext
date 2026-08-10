//! Decoding through Audio Toolbox: the bytes read through an audio file's
//! callbacks, converted by an extended audio file to `f32` interleaved at
//! the file's own rate and channels. It reads what Apple's codecs do: MP3,
//! AAC and ALAC in MP4 or ADTS, FLAC, AIFF, CAF.

use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

use super::{AudioBuffer, AudioBufferList, AudioStreamBasicDescription, OSStatus, code};
use super::{FLAG_IS_FLOAT, FLAG_IS_PACKED, FORMAT_LINEAR_PCM};
use crate::decode::Decode;
use crate::{Error, Result};

type AudioFileId = *mut c_void;
type ExtAudioFileRef = *mut c_void;
type ReadProc = unsafe extern "C" fn(*mut c_void, i64, u32, *mut c_void, *mut u32) -> OSStatus;
type WriteProc = unsafe extern "C" fn(*mut c_void, i64, u32, *const c_void, *mut u32) -> OSStatus;
type GetSizeProc = unsafe extern "C" fn(*mut c_void) -> i64;
type SetSizeProc = unsafe extern "C" fn(*mut c_void, i64) -> OSStatus;

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn AudioFileOpenWithCallbacks(
        client: *mut c_void,
        read: ReadProc,
        write: Option<WriteProc>,
        get_size: GetSizeProc,
        set_size: Option<SetSizeProc>,
        type_hint: u32,
        file: *mut AudioFileId,
    ) -> OSStatus;
    fn AudioFileClose(file: AudioFileId) -> OSStatus;
    fn ExtAudioFileWrapAudioFileID(
        file: AudioFileId,
        for_writing: u8,
        ext: *mut ExtAudioFileRef,
    ) -> OSStatus;
    fn ExtAudioFileDispose(ext: ExtAudioFileRef) -> OSStatus;
    fn ExtAudioFileGetProperty(
        ext: ExtAudioFileRef,
        property: u32,
        size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn ExtAudioFileSetProperty(
        ext: ExtAudioFileRef,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn ExtAudioFileRead(
        ext: ExtAudioFileRef,
        frames: *mut u32,
        data: *mut AudioBufferList,
    ) -> OSStatus;
    fn ExtAudioFileSeek(ext: ExtAudioFileRef, frame: i64) -> OSStatus;
}

const PROPERTY_FILE_DATA_FORMAT: u32 = code(b"ffmt");
const PROPERTY_CLIENT_DATA_FORMAT: u32 = code(b"cfmt");
const PROPERTY_FILE_LENGTH_FRAMES: u32 = code(b"#frm");

fn failed(what: &str, status: OSStatus) -> Error {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic()) {
        Error::Format(format!("{what}: '{}'", String::from_utf8_lossy(&bytes)))
    } else {
        Error::Format(format!("{what}: {status}"))
    }
}

/// The file type the bytes look to be, as a hint for those Audio Toolbox
/// does not tell by their start alone.
fn hint(bytes: &[u8]) -> u32 {
    match bytes {
        [b'I', b'D', b'3', ..] => code(b"MPG3"),
        [0xFF, second, ..] if second & 0xF6 == 0xF0 => code(b"adts"),
        [0xFF, second, ..] if second & 0xE0 == 0xE0 => code(b"MPG3"),
        [b'f', b'L', b'a', b'C', ..] => code(b"flac"),
        [_, _, _, _, b'f', b't', b'y', b'p', ..] => code(b"m4af"),
        [b'c', b'a', b'f', b'f', ..] => code(b"caff"),
        [b'F', b'O', b'R', b'M', ..] => code(b"AIFF"),
        _ => 0,
    }
}

/// Copies the bytes asked for out of the file's bytes.
unsafe extern "C" fn read_bytes(
    client: *mut c_void,
    position: i64,
    count: u32,
    buffer: *mut c_void,
    actual: *mut u32,
) -> OSStatus {
    // SAFETY: `client` is the decoder's boxed bytes, alive while the audio
    // file is open; `buffer` holds `count` bytes, as Audio Toolbox asks.
    unsafe {
        let bytes: &[u8] = &*client.cast::<Arc<[u8]>>();
        let start = usize::try_from(position)
            .unwrap_or(usize::MAX)
            .min(bytes.len());
        let n = (count as usize).min(bytes.len() - start);
        ptr::copy_nonoverlapping(bytes.as_ptr().add(start), buffer.cast(), n);
        *actual = n as u32;
    }
    0
}

unsafe extern "C" fn bytes_size(client: *mut c_void) -> i64 {
    // SAFETY: as in `read_bytes`.
    let bytes: &Arc<[u8]> = unsafe { &*client.cast::<Arc<[u8]>>() };
    bytes.len() as i64
}

/// A file's sound, read through Audio Toolbox.
pub(crate) struct Reader {
    /// What the audio file reads, at an address that stays put.
    bytes: Box<Arc<[u8]>>,
    file: AudioFileId,
    ext: ExtAudioFileRef,
    channels: u16,
    sample_rate: u32,
    frames: Option<u64>,
}

// SAFETY: the audio file and the extended one are used by one thread at a
// time, through `&mut self`, as Audio Toolbox allows from any thread.
unsafe impl Send for Reader {}

pub(crate) fn decoder(bytes: Arc<[u8]>) -> Result<Box<dyn Decode>> {
    let type_hint = hint(&bytes);
    let mut reader = Reader {
        bytes: Box::new(bytes),
        file: ptr::null_mut(),
        ext: ptr::null_mut(),
        channels: 0,
        sample_rate: 0,
        frames: None,
    };
    let client: *mut Arc<[u8]> = &mut *reader.bytes;
    // SAFETY: the callbacks read the boxed bytes, which outlive the files:
    // `Reader::drop` closes both first. Each property is read into, or set
    // from, a value of the type and size Audio Toolbox defines for it.
    unsafe {
        let status = AudioFileOpenWithCallbacks(
            client.cast(),
            read_bytes,
            None,
            bytes_size,
            None,
            type_hint,
            &mut reader.file,
        );
        if status != 0 {
            reader.file = ptr::null_mut();
            return Err(failed("Audio Toolbox does not read it", status));
        }
        let status = ExtAudioFileWrapAudioFileID(reader.file, 0, &mut reader.ext);
        if status != 0 {
            reader.ext = ptr::null_mut();
            return Err(failed("Audio Toolbox does not convert it", status));
        }
        let mut file = AudioStreamBasicDescription::default();
        let mut size = size_of::<AudioStreamBasicDescription>() as u32;
        let status = ExtAudioFileGetProperty(
            reader.ext,
            PROPERTY_FILE_DATA_FORMAT,
            &mut size,
            (&raw mut file).cast(),
        );
        if status != 0 || file.channels_per_frame == 0 || file.sample_rate < 1.0 {
            return Err(failed("its format", status));
        }
        reader.channels = file.channels_per_frame.min(u32::from(u16::MAX)) as u16;
        reader.sample_rate = file.sample_rate.round() as u32;
        let client_format = AudioStreamBasicDescription {
            sample_rate: file.sample_rate,
            format_id: FORMAT_LINEAR_PCM,
            format_flags: FLAG_IS_FLOAT | FLAG_IS_PACKED,
            bytes_per_packet: 4 * file.channels_per_frame,
            frames_per_packet: 1,
            bytes_per_frame: 4 * file.channels_per_frame,
            channels_per_frame: file.channels_per_frame,
            bits_per_channel: 32,
            reserved: 0,
        };
        let status = ExtAudioFileSetProperty(
            reader.ext,
            PROPERTY_CLIENT_DATA_FORMAT,
            size_of::<AudioStreamBasicDescription>() as u32,
            (&raw const client_format).cast(),
        );
        if status != 0 {
            return Err(failed("converting it to samples", status));
        }
        let mut frames = 0i64;
        let mut size = size_of::<i64>() as u32;
        if ExtAudioFileGetProperty(
            reader.ext,
            PROPERTY_FILE_LENGTH_FRAMES,
            &mut size,
            (&raw mut frames).cast(),
        ) == 0
            && frames > 0
        {
            reader.frames = Some(frames as u64);
        }
    }
    Ok(Box::new(reader))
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
        let frames = frames.min(u32::MAX as usize / 4 / channels);
        out.reserve(frames * channels);
        let start = out.len();
        let mut list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: u32::from(self.channels),
                data_byte_size: (frames * channels * 4) as u32,
                // SAFETY: within the capacity just reserved.
                data: unsafe { out.as_mut_ptr().add(start) }.cast(),
            }],
        };
        let mut read = frames as u32;
        // SAFETY: the list points at room for `frames` frames of the client
        // format; Audio Toolbox writes at most that and says how many.
        let status = unsafe { ExtAudioFileRead(self.ext, &mut read, &mut list) };
        if status != 0 {
            return Err(failed("reading it", status));
        }
        let read = (read as usize).min(frames);
        // SAFETY: Audio Toolbox wrote `read` frames into the reserved room.
        unsafe { out.set_len(start + read * channels) };
        Ok(read)
    }

    fn seek(&mut self, frame: u64) -> Result<()> {
        // SAFETY: an open extended audio file.
        let status = unsafe { ExtAudioFileSeek(self.ext, frame.min(i64::MAX as u64) as i64) };
        if status != 0 {
            return Err(failed("seeking in it", status));
        }
        Ok(())
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: each is closed once, the extended file before the file it
        // wraps, and both before the bytes they read go.
        unsafe {
            if !self.ext.is_null() {
                ExtAudioFileDispose(self.ext);
            }
            if !self.file.is_null() {
                AudioFileClose(self.file);
            }
        }
    }
}
