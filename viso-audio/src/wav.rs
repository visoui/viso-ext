//! WAV, read and written by the crate itself. It reads RIFF `WAVE` files
//! of integer PCM at 8, 16, 24 or 32 bits or float at 32 or 64, plain or
//! extensible: malformed input is an error, never a panic, and nothing is
//! allocated beyond what the bytes hold. It writes 16-bit PCM, dithered.

use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::ops::Range;
use std::sync::Arc;

use crate::decode::Decode;
use crate::encode::{Encode, Out, file_error};
use crate::{Error, Format, Result};

const PCM: u16 = 1;
const FLOAT: u16 = 3;
const EXTENSIBLE: u16 = 0xFFFE;

pub(crate) fn is_wav(bytes: &[u8]) -> bool {
    bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WAVE"
}

fn malformed(what: &str) -> Error {
    Error::Format(format!("a malformed WAV file: {what}"))
}

fn u16_at(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

struct Layout {
    format: u16,
    channels: u16,
    sample_rate: u32,
    bits: u16,
    align: usize,
}

/// A WAV file's samples, read a block at a time.
pub(crate) struct Reader {
    bytes: Arc<[u8]>,
    /// Where the samples start and end in the bytes.
    data: Range<usize>,
    format: u16,
    bits: u16,
    channels: u16,
    sample_rate: u32,
    align: usize,
    /// The next frame to read.
    at: usize,
}

impl Reader {
    pub(crate) fn new(bytes: Arc<[u8]>) -> Result<Reader> {
        if !is_wav(&bytes) {
            return Err(Error::Format("not a WAV file".into()));
        }
        let mut layout = None;
        let mut data = None;
        let mut at = 12;
        while at + 8 <= bytes.len() {
            let id = &bytes[at..at + 4];
            let size = u32_at(&bytes, at + 4).ok_or_else(|| malformed("a chunk"))? as usize;
            let body = at + 8;
            // A data chunk may claim more than was written: what is there
            // plays.
            let end = body.saturating_add(size).min(bytes.len());
            let chunk = &bytes[body..end];
            match id {
                b"fmt " => {
                    let field = |at| u16_at(chunk, at).ok_or_else(|| malformed("the format"));
                    let mut format = field(0)?;
                    let channels = field(2)?;
                    let sample_rate = u32_at(chunk, 4).ok_or_else(|| malformed("the format"))?;
                    let align = usize::from(field(12)?);
                    let bits = field(14)?;
                    if format == EXTENSIBLE {
                        // The sub-format GUID's first two bytes name the
                        // format.
                        format = u16_at(chunk, 24).ok_or_else(|| malformed("the sub-format"))?;
                    }
                    layout = Some(Layout {
                        format,
                        channels,
                        sample_rate,
                        bits,
                        align,
                    });
                }
                b"data" => data = Some(body..end),
                _ => {}
            }
            // Chunks are padded to even sizes.
            at = body.saturating_add(size).saturating_add(size & 1);
        }
        let Layout {
            format,
            channels,
            sample_rate,
            bits,
            align,
        } = layout.ok_or_else(|| malformed("no format"))?;
        let data = data.ok_or_else(|| malformed("no data"))?;
        if channels == 0 || sample_rate == 0 {
            return Err(malformed("no channels or no rate"));
        }
        let width = usize::from(bits.div_ceil(8));
        if width == 0 || align != width * usize::from(channels) {
            return Err(malformed("the frame size"));
        }
        if !matches!((format, bits), (PCM, 8 | 16 | 24 | 32) | (FLOAT, 32 | 64)) {
            return Err(Error::Format(format!(
                "a WAV file of format {format} at {bits} bits"
            )));
        }
        let data = data.start..data.start + (data.end - data.start) / align * align;
        Ok(Reader {
            bytes,
            data,
            format,
            bits,
            channels,
            sample_rate,
            align,
            at: 0,
        })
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
        Some(((self.data.end - self.data.start) / self.align) as u64)
    }

    fn read(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize> {
        let start = (self.data.start + self.at * self.align).min(self.data.end);
        let end = start
            .saturating_add(frames.saturating_mul(self.align))
            .min(self.data.end);
        let data = &self.bytes[start..end];
        let read = data.len() / self.align;
        self.at += read;
        match (self.format, self.bits) {
            (PCM, 8) => out.extend(data.iter().map(|&b| (f32::from(b) - 128.0) / 128.0)),
            (PCM, 16) => out.extend(
                data.as_chunks()
                    .0
                    .iter()
                    .map(|&b| f32::from(i16::from_le_bytes(b)) / 32_768.0),
            ),
            (PCM, 24) => out.extend(
                data.as_chunks()
                    .0
                    .iter()
                    .map(|&[a, b, c]| (i32::from_le_bytes([0, a, b, c]) >> 8) as f32 / 8_388_608.0),
            ),
            (PCM, 32) => out.extend(
                data.as_chunks()
                    .0
                    .iter()
                    .map(|&b| (f64::from(i32::from_le_bytes(b)) / 2_147_483_648.0) as f32),
            ),
            (FLOAT, 32) => out.extend(data.as_chunks().0.iter().map(|&b| f32::from_le_bytes(b))),
            _ => out.extend(
                data.as_chunks()
                    .0
                    .iter()
                    .map(|&b| f64::from_le_bytes(b) as f32),
            ),
        }
        Ok(read)
    }

    fn seek(&mut self, frame: u64) -> Result<()> {
        self.at = usize::try_from(frame).unwrap_or(usize::MAX);
        Ok(())
    }
}

/// The bytes before a written file's samples.
const HEADER: u64 = 44;

/// 16-bit PCM written as it comes, its lengths filled in at the end.
pub(crate) struct Writer<W: Write + Seek> {
    out: BufWriter<W>,
    channels: u16,
    /// The bytes of samples written.
    written: u64,
    /// The dither's noise, from a xorshift.
    noise: u32,
    bytes: Vec<u8>,
}

impl<W: Write + Seek> Writer<W> {
    pub(crate) fn new(out: W, format: Format) -> Result<Writer<W>> {
        let channels = format.channels.max(1);
        let mut writer = Writer {
            out: BufWriter::with_capacity(64 * 1024, out),
            channels,
            written: 0,
            noise: 0x9E37_79B9,
            bytes: Vec::new(),
        };
        writer.header(format.sample_rate)?;
        Ok(writer)
    }

    fn header(&mut self, rate: u32) -> Result<()> {
        let channels = self.channels;
        let data = u32::try_from(self.written).unwrap_or(u32::MAX);
        let mut header = Vec::with_capacity(HEADER as usize);
        header.extend_from_slice(b"RIFF");
        header.extend_from_slice(&(36u32.saturating_add(data)).to_le_bytes());
        header.extend_from_slice(b"WAVEfmt ");
        header.extend_from_slice(&16u32.to_le_bytes());
        header.extend_from_slice(&PCM.to_le_bytes());
        header.extend_from_slice(&channels.to_le_bytes());
        header.extend_from_slice(&rate.to_le_bytes());
        header.extend_from_slice(&(rate * 2 * u32::from(channels)).to_le_bytes());
        header.extend_from_slice(&(2 * channels).to_le_bytes());
        header.extend_from_slice(&16u16.to_le_bytes());
        header.extend_from_slice(b"data");
        header.extend_from_slice(&data.to_le_bytes());
        self.out.write_all(&header).map_err(file_error)
    }

    /// Uniform noise of one step either side, from two draws: triangular
    /// dither, so the quantizing leaves no distortion behind.
    fn dither(&mut self) -> f32 {
        let mut draw = || {
            self.noise ^= self.noise << 13;
            self.noise ^= self.noise >> 17;
            self.noise ^= self.noise << 5;
            self.noise as f32 / u32::MAX as f32
        };
        draw() - draw()
    }

    /// Writes out what is buffered and the lengths, handing back the target.
    pub(crate) fn close(mut self) -> Result<W> {
        let data = self.written;
        self.out.seek(SeekFrom::Start(4)).map_err(file_error)?;
        self.out
            .write_all(&(36 + data as u32).to_le_bytes())
            .map_err(file_error)?;
        self.out.seek(SeekFrom::Start(40)).map_err(file_error)?;
        self.out
            .write_all(&(data as u32).to_le_bytes())
            .map_err(file_error)?;
        self.out.seek(SeekFrom::End(0)).map_err(file_error)?;
        self.out
            .into_inner()
            .map_err(|e| file_error(e.into_error()))
    }
}

impl<W: Out> Encode for Writer<W> {
    fn write(&mut self, samples: &[f32]) -> Result<()> {
        let bytes = samples.len() as u64 * 2;
        if HEADER + self.written + bytes > u64::from(u32::MAX) {
            return Err(Error::File("a WAV file holds at most 4 GB".into()));
        }
        let mut out = std::mem::take(&mut self.bytes);
        out.clear();
        for &sample in samples {
            let level = sample.clamp(-1.0, 1.0) * 32_768.0 + self.dither();
            let value = level.round().clamp(-32_768.0, 32_767.0) as i16;
            out.extend_from_slice(&value.to_le_bytes());
        }
        let written = self.out.write_all(&out).map_err(file_error);
        self.bytes = out;
        written?;
        self.written += bytes;
        Ok(())
    }

    fn finish(self: Box<Self>) -> Result<Option<Vec<u8>>> {
        self.close().map(Out::bytes)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::Sound;

    #[test]
    fn what_is_written_reads_back() {
        let samples: Vec<f32> = (0..2_000).map(|i| (i as f32 * 0.01).sin() * 0.8).collect();
        let format = Format {
            sample_rate: 22_050,
            channels: 2,
        };
        let mut writer = Writer::new(std::io::Cursor::new(Vec::new()), format).unwrap();
        writer.write(&samples[..1_000]).unwrap();
        writer.write(&samples[1_000..]).unwrap();
        let bytes = writer.close().unwrap().into_inner();
        assert_eq!(bytes.len(), 44 + 4_000);
        let sound = decode(&bytes).unwrap();
        assert_eq!(
            (sound.channels(), sound.sample_rate(), sound.frames()),
            (2, 22_050, 1_000)
        );
        for (got, want) in sound.samples().iter().zip(&samples) {
            assert!((got - want).abs() < 2.0 / 32_768.0, "{got} for {want}");
        }
    }

    fn decode(bytes: &[u8]) -> Result<Sound> {
        crate::decode::whole(Box::new(Reader::new(bytes.into())?))
    }

    /// A WAV file of `samples`, at `bits` of integer PCM, or float at 32.
    pub(crate) fn wav(
        samples: &[f32],
        channels: u16,
        rate: u32,
        bits: u16,
        float: bool,
    ) -> Vec<u8> {
        let width = usize::from(bits / 8);
        let mut data = Vec::new();
        for &s in samples {
            match (float, bits) {
                (true, _) => data.extend_from_slice(&s.to_le_bytes()),
                (false, 8) => data.push(((s * 127.0) + 128.0) as u8),
                (false, 16) => data.extend_from_slice(&((s * 32_767.0) as i16).to_le_bytes()),
                (false, 24) => {
                    data.extend_from_slice(&((s * 8_388_607.0) as i32).to_le_bytes()[..3])
                }
                _ => {
                    data.extend_from_slice(&((f64::from(s) * 2_147_483_647.0) as i32).to_le_bytes())
                }
            }
        }
        let align = width * usize::from(channels);
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + data.len() as u32 + 10).to_le_bytes());
        out.extend_from_slice(b"WAVE");
        // A chunk to skip, odd-sized so its padding is honoured.
        out.extend_from_slice(b"LIST");
        out.extend_from_slice(&1u32.to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&(if float { FLOAT } else { PCM }).to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        out.extend_from_slice(&(rate * align as u32).to_le_bytes());
        out.extend_from_slice(&(align as u16).to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn reads_each_width() {
        let samples = [0.0, 0.5, -0.5, 0.25, -1.0, 0.75];
        for (bits, float, within) in [
            (8, false, 0.01),
            (16, false, 1e-4),
            (24, false, 1e-6),
            (32, false, 1e-6),
            (32, true, 0.0),
        ] {
            let sound = decode(&wav(&samples, 2, 44_100, bits, float)).unwrap();
            assert_eq!(
                (sound.channels(), sound.sample_rate(), sound.frames()),
                (2, 44_100, 3)
            );
            for (got, want) in sound.samples().iter().zip(samples) {
                assert!(
                    (got - want).abs() <= within,
                    "{bits} bits: {got} for {want}"
                );
            }
        }
    }

    #[test]
    fn malformed_files_are_errors() {
        let good = wav(&[0.1; 8], 1, 8_000, 16, false);
        for cut in [0, 4, 12, 20, 30, 44] {
            assert!(decode(&good[..cut]).is_err() || cut >= 44, "cut at {cut}");
        }
        let mut bad = good.clone();
        bad[34 + 10] = 9; // the bits
        assert!(decode(&bad).is_err());
        // A data chunk claiming more than is there plays what is.
        let mut long = good.clone();
        let at = long.len() - 16 - 4;
        long[at..at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(decode(&long).unwrap().frames(), 8);
    }
}
