//! Encoding through Audio Toolbox: an extended audio file writing AAC into
//! an MPEG-4 file, converting from `f32` interleaved samples as they come,
//! at the bitrate nearest the one asked that the encoder takes.

use std::ffi::c_void;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::ptr;

use super::{AudioBuffer, AudioBufferList, AudioStreamBasicDescription, OSStatus, code};
use super::{FLAG_IS_FLOAT, FLAG_IS_PACKED, FORMAT_LINEAR_PCM};
use crate::encode::Encode;
use crate::{Error, Format, Result};

type ExtAudioFileRef = *mut c_void;
type AudioConverterRef = *mut c_void;
type CFUrlRef = *const c_void;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct AudioValueRange {
    minimum: f64,
    maximum: f64,
}

#[link(name = "AudioToolbox", kind = "framework")]
unsafe extern "C" {
    fn ExtAudioFileCreateWithURL(
        url: CFUrlRef,
        file_type: u32,
        format: *const AudioStreamBasicDescription,
        layout: *const c_void,
        flags: u32,
        ext: *mut ExtAudioFileRef,
    ) -> OSStatus;
    fn ExtAudioFileSetProperty(
        ext: ExtAudioFileRef,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn ExtAudioFileGetProperty(
        ext: ExtAudioFileRef,
        property: u32,
        size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn ExtAudioFileWrite(
        ext: ExtAudioFileRef,
        frames: u32,
        data: *const AudioBufferList,
    ) -> OSStatus;
    fn ExtAudioFileDispose(ext: ExtAudioFileRef) -> OSStatus;
    fn AudioFormatGetProperty(
        property: u32,
        specifier_size: u32,
        specifier: *const c_void,
        size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn AudioConverterGetPropertyInfo(
        converter: AudioConverterRef,
        property: u32,
        size: *mut u32,
        writable: *mut u8,
    ) -> OSStatus;
    fn AudioConverterGetProperty(
        converter: AudioConverterRef,
        property: u32,
        size: *mut u32,
        data: *mut c_void,
    ) -> OSStatus;
    fn AudioConverterSetProperty(
        converter: AudioConverterRef,
        property: u32,
        size: u32,
        data: *const c_void,
    ) -> OSStatus;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFURLCreateFromFileSystemRepresentation(
        allocator: *const c_void,
        path: *const u8,
        length: isize,
        directory: u8,
    ) -> CFUrlRef;
    fn CFRelease(object: *const c_void);
}

const FORMAT_AAC: u32 = code(b"aac ");
const FILE_M4A: u32 = code(b"m4af");
const FLAG_ERASE_FILE: u32 = 1;
const PROPERTY_FORMAT_INFO: u32 = code(b"fmti");
const PROPERTY_CLIENT_DATA_FORMAT: u32 = code(b"cfmt");
const PROPERTY_AUDIO_CONVERTER: u32 = code(b"acnv");
const PROPERTY_CONVERTER_CONFIG: u32 = code(b"acfg");
const PROPERTY_APPLICABLE_BIT_RATES: u32 = code(b"aebr");
const PROPERTY_BIT_RATE: u32 = code(b"brat");

fn failed(what: &str, status: OSStatus) -> Error {
    let bytes = status.to_be_bytes();
    if bytes.iter().all(|b| b.is_ascii_graphic()) {
        Error::File(format!("{what}: '{}'", String::from_utf8_lossy(&bytes)))
    } else {
        Error::File(format!("{what}: {status}"))
    }
}

/// AAC written into a file through an extended audio file.
pub(crate) struct Writer {
    ext: ExtAudioFileRef,
    channels: u16,
}

// SAFETY: the extended audio file is used by one thread at a time, through
// `&mut self`, as Audio Toolbox allows from any thread.
unsafe impl Send for Writer {}

/// The bitrate of `ranges` nearest `wanted`.
fn nearest(ranges: &[AudioValueRange], wanted: u32) -> Option<u32> {
    let wanted = f64::from(wanted);
    ranges
        .iter()
        .map(|range| wanted.clamp(range.minimum, range.maximum.max(range.minimum)))
        .min_by(|a, b| (a - wanted).abs().total_cmp(&(b - wanted).abs()))
        .map(|rate| rate as u32)
}

pub(crate) fn encoder(path: &Path, format: Format, bitrate: u32) -> Result<Box<dyn Encode>> {
    let channels = u32::from(format.channels.max(1));
    let mut aac = AudioStreamBasicDescription {
        sample_rate: f64::from(format.sample_rate),
        format_id: FORMAT_AAC,
        channels_per_frame: channels,
        ..Default::default()
    };
    let client = AudioStreamBasicDescription {
        sample_rate: f64::from(format.sample_rate),
        format_id: FORMAT_LINEAR_PCM,
        format_flags: FLAG_IS_FLOAT | FLAG_IS_PACKED,
        bytes_per_packet: 4 * channels,
        frames_per_packet: 1,
        bytes_per_frame: 4 * channels,
        channels_per_frame: channels,
        bits_per_channel: 32,
        reserved: 0,
    };
    let bytes = path.as_os_str().as_bytes();
    // SAFETY: each call is made with the sizes of what it writes into; the
    // URL is released once used, and the file disposed on failure.
    unsafe {
        let mut size = size_of::<AudioStreamBasicDescription>() as u32;
        let status = AudioFormatGetProperty(
            PROPERTY_FORMAT_INFO,
            0,
            ptr::null(),
            &mut size,
            (&raw mut aac).cast(),
        );
        if status != 0 {
            return Err(failed("AAC at this rate and channels", status));
        }
        let url = CFURLCreateFromFileSystemRepresentation(
            ptr::null(),
            bytes.as_ptr(),
            bytes.len() as isize,
            0,
        );
        if url.is_null() {
            return Err(Error::File(format!("no URL for {}", path.display())));
        }
        let mut ext = ptr::null_mut();
        let status =
            ExtAudioFileCreateWithURL(url, FILE_M4A, &aac, ptr::null(), FLAG_ERASE_FILE, &mut ext);
        CFRelease(url);
        if status != 0 || ext.is_null() {
            return Err(failed(&format!("creating {}", path.display()), status));
        }
        let writer = Writer {
            ext,
            channels: format.channels.max(1),
        };
        let status = ExtAudioFileSetProperty(
            ext,
            PROPERTY_CLIENT_DATA_FORMAT,
            size_of::<AudioStreamBasicDescription>() as u32,
            (&raw const client).cast(),
        );
        if status != 0 {
            return Err(failed("encoding from samples", status));
        }
        writer.set_bitrate(bitrate);
        Ok(Box::new(writer))
    }
}

impl Writer {
    /// Asks the encoder for the bitrate nearest `bitrate` it takes; one it
    /// does not take leaves its own.
    fn set_bitrate(&self, bitrate: u32) {
        // SAFETY: the converter is the file's own, borrowed; the ranges
        // read fit the buffer sized from what the converter says.
        unsafe {
            let mut converter: AudioConverterRef = ptr::null_mut();
            let mut size = size_of::<AudioConverterRef>() as u32;
            if ExtAudioFileGetProperty(
                self.ext,
                PROPERTY_AUDIO_CONVERTER,
                &mut size,
                (&raw mut converter).cast(),
            ) != 0
                || converter.is_null()
            {
                return;
            }
            let mut size = 0;
            if AudioConverterGetPropertyInfo(
                converter,
                PROPERTY_APPLICABLE_BIT_RATES,
                &mut size,
                ptr::null_mut(),
            ) != 0
            {
                return;
            }
            let mut ranges =
                vec![AudioValueRange::default(); size as usize / size_of::<AudioValueRange>()];
            let mut size = (ranges.len() * size_of::<AudioValueRange>()) as u32;
            if AudioConverterGetProperty(
                converter,
                PROPERTY_APPLICABLE_BIT_RATES,
                &mut size,
                ranges.as_mut_ptr().cast(),
            ) != 0
            {
                return;
            }
            ranges.truncate(size as usize / size_of::<AudioValueRange>());
            let Some(rate) = nearest(&ranges, bitrate) else {
                return;
            };
            if AudioConverterSetProperty(
                converter,
                PROPERTY_BIT_RATE,
                size_of::<u32>() as u32,
                (&raw const rate).cast(),
            ) != 0
            {
                return;
            }
            // The file takes up the converter's new settings.
            let none: *const c_void = ptr::null();
            ExtAudioFileSetProperty(
                self.ext,
                PROPERTY_CONVERTER_CONFIG,
                size_of::<*const c_void>() as u32,
                (&raw const none).cast(),
            );
        }
    }
}

impl Encode for Writer {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        let channels = usize::from(self.channels);
        let frames = samples.len() / channels;
        if frames == 0 {
            return Ok(());
        }
        let list = AudioBufferList {
            number_buffers: 1,
            buffers: [AudioBuffer {
                number_channels: u32::from(self.channels),
                data_byte_size: (frames * channels * 4) as u32,
                data: samples.as_ptr().cast_mut().cast(),
            }],
        };
        // SAFETY: the list describes `samples`, which outlive the call and
        // are only read.
        let status = unsafe { ExtAudioFileWrite(self.ext, frames as u32, &list) };
        if status != 0 {
            return Err(failed("writing", status));
        }
        Ok(())
    }

    fn finish(mut self: Box<Self>) -> Result<Option<Vec<u8>>> {
        let ext = std::mem::replace(&mut self.ext, ptr::null_mut());
        // SAFETY: disposing writes the rest out and closes the file, once.
        let status = unsafe { ExtAudioFileDispose(ext) };
        if status != 0 {
            return Err(failed("finishing", status));
        }
        Ok(None)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if !self.ext.is_null() {
            // SAFETY: a file not finished is closed once.
            unsafe { ExtAudioFileDispose(self.ext) };
        }
    }
}
