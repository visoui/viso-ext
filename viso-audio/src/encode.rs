//! Writing sound: WAV by the crate itself, AAC in MPEG-4 through the
//! platform's encoder, to a file or to memory.

use std::fs::File;
use std::io::{Cursor, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

use crate::{Error, Format, Result};

/// How a recording is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// 16-bit PCM in a WAV file: exact, and about 11 MB a minute in stereo
    /// at 48 kHz. Written everywhere.
    Wav,
    /// AAC in an MPEG-4 audio (`.m4a`) file, at about `bitrate` bits a
    /// second as the platform's encoder allows: about 1 MB a minute at
    /// 128 kbps. Written through Audio Toolbox, the NDK's media codecs,
    /// Media Foundation, GStreamer where an AAC encoder is installed, and
    /// in the browser where its recorder writes MPEG-4.
    Aac { bitrate: u32 },
}

/// Turns samples into a file's bytes.
pub(crate) trait Encode: Send {
    /// Writes interleaved samples in the format it was opened for.
    fn write(&mut self, samples: &[f32]) -> Result<()>;
    /// Writes out what it holds and closes its file; the bytes, where it
    /// wrote to memory.
    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>>;
}

pub(crate) fn file_error(error: std::io::Error) -> Error {
    Error::File(error.to_string())
}

/// Where an encoder writes.
#[derive(Clone, Debug)]
pub(crate) enum Target {
    File(PathBuf),
    Memory,
}

/// What a WAV writer writes into.
pub(crate) trait Out: Write + Seek + Send {
    /// The bytes written, where they are held.
    fn bytes(self) -> Option<Vec<u8>>;
}

impl Out for File {
    fn bytes(self) -> Option<Vec<u8>> {
        None
    }
}

impl Out for Cursor<Vec<u8>> {
    fn bytes(self) -> Option<Vec<u8>> {
        Some(self.into_inner())
    }
}

/// The rates AAC is written at.
const AAC_RATES: [u32; 9] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
];

/// The format `encoding` writes samples of `format` in: AAC at a rate its
/// encoder takes, the nearest above, else 48 kHz.
pub(crate) fn written(encoding: Encoding, format: Format) -> Format {
    match encoding {
        Encoding::Wav => format,
        Encoding::Aac { .. } => {
            let rates = crate::imp::AAC_RATES.unwrap_or(&AAC_RATES);
            let rate = rates.iter().copied().find(|&r| r >= format.sample_rate);
            Format {
                sample_rate: rate.unwrap_or(48_000),
                channels: format.channels,
            }
        }
    }
}

/// An encoder writing `encoding` to `target`, of samples in `format`,
/// which [`written`] gives.
pub(crate) fn open(encoding: Encoding, target: &Target, format: Format) -> Result<Box<dyn Encode>> {
    match (encoding, target) {
        (Encoding::Wav, Target::File(path)) => {
            let file = File::create(path).map_err(file_error)?;
            Ok(Box::new(crate::wav::Writer::new(file, format)?))
        }
        (Encoding::Wav, Target::Memory) => {
            let memory = Cursor::new(Vec::new());
            Ok(Box::new(crate::wav::Writer::new(memory, format)?))
        }
        (Encoding::Aac { bitrate }, Target::File(path)) => {
            crate::imp::encoder(path, format, bitrate)
        }
        (Encoding::Aac { bitrate }, Target::Memory) => {
            // The platforms' encoders write files: one of its own, read back.
            let path = scratch_path();
            let encoder = crate::imp::encoder(&path, format, bitrate);
            let scratch = Scratch { path };
            Ok(Box::new(InMemory {
                encoder: Some(encoder?),
                scratch,
            }))
        }
    }
}

/// A file of the crate's own in the temporary directory.
fn scratch_path() -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("viso-audio-{}-{n}.m4a", std::process::id()))
}

/// A file removed when let go.
struct Scratch {
    path: PathBuf,
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// An encoder writing to a scratch file, read back as it finishes.
struct InMemory {
    encoder: Option<Box<dyn Encode>>,
    scratch: Scratch,
}

impl Encode for InMemory {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        match &mut self.encoder {
            Some(encoder) => encoder.write(samples),
            None => Ok(()),
        }
    }

    fn finish(mut self: Box<Self>) -> Result<Option<Vec<u8>>> {
        if let Some(encoder) = self.encoder.take() {
            encoder.finish()?;
        }
        read(&self.scratch.path).map(Some)
    }
}

fn read(path: &Path) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(file_error)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Sound;

    /// The tone's frequency on `channel`, by its rising zero crossings
    /// across the middle of the sound.
    pub(crate) fn frequency(sound: &Sound, channel: usize) -> f64 {
        let channels = usize::from(sound.channels());
        let samples: Vec<f32> = sound
            .samples()
            .iter()
            .skip(channel)
            .step_by(channels)
            .copied()
            .collect();
        let (from, to) = (samples.len() / 5, samples.len() * 4 / 5);
        let rising: Vec<usize> = (from + 1..to)
            .filter(|&i| samples[i - 1] < 0.0 && samples[i] >= 0.0)
            .collect();
        let (first, last) = (rising[0], rising[rising.len() - 1]);
        (rising.len() - 1) as f64 * f64::from(sound.sample_rate()) / (last - first) as f64
    }

    /// Half a second of 440 Hz on the left and 660 Hz on the right.
    pub(crate) fn tone(rate: u32) -> Vec<f32> {
        (0..rate / 2)
            .flat_map(|i| {
                let t = i as f32 / rate as f32;
                [
                    (t * 440.0 * std::f32::consts::TAU).sin() * 0.5,
                    (t * 660.0 * std::f32::consts::TAU).sin() * 0.5,
                ]
            })
            .collect()
    }

    fn round_trip(encoding: Encoding) -> Option<Sound> {
        let format = Format {
            sample_rate: 48_000,
            channels: 2,
        };
        let mut encoder = match open(encoding, &Target::Memory, format) {
            Ok(encoder) => encoder,
            // A platform without an encoder, as Linux without one for AAC.
            Err(Error::Unsupported) => return None,
            Err(error) => panic!("{encoding:?}: {error}"),
        };
        for block in tone(48_000).chunks(1_000) {
            encoder.write(block).unwrap();
        }
        let bytes = encoder.finish().unwrap().unwrap();
        Some(Sound::decode(bytes).unwrap())
    }

    #[test]
    fn what_is_encoded_decodes_back() {
        for encoding in [Encoding::Wav, Encoding::Aac { bitrate: 128_000 }] {
            let Some(sound) = round_trip(encoding) else {
                println!("{encoding:?}: no encoder here");
                continue;
            };
            assert_eq!(
                (sound.channels(), sound.sample_rate()),
                (2, 48_000),
                "{encoding:?}"
            );
            // AAC comes back longer where the file does not say how much of
            // its first and last blocks the encoder padded, as Android's
            // muxer does not.
            let seconds = sound.duration().as_secs_f64();
            assert!((0.49..0.6).contains(&seconds), "{encoding:?}: {seconds} s");
            for (channel, want) in [(0, 440.0), (1, 660.0)] {
                let got = frequency(&sound, channel);
                assert!(
                    (got - want).abs() < want * 0.01,
                    "{encoding:?}: {channel} at {got} Hz"
                );
            }
        }
    }

    #[test]
    fn a_file_is_written_where_asked() {
        let path = scratch_path().with_extension("wav");
        let format = Format {
            sample_rate: 16_000,
            channels: 1,
        };
        let mut encoder = open(Encoding::Wav, &Target::File(path.clone()), format).unwrap();
        encoder.write(&[0.25; 1_600]).unwrap();
        assert_eq!(encoder.finish().unwrap(), None);
        let sound = Sound::decode(std::fs::read(&path).unwrap()).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(sound.frames(), 1_600);
    }
}
