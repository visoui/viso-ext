//! Reading a file's sound from its bytes, a block at a time. WAV is read by
//! the crate; Ogg Vorbis by the crate where the platform has no decoder for
//! it (Apple's and Windows'); everything else by the platform's decoders,
//! which take what they know: MP3, AAC, FLAC and more.

use std::sync::Arc;

use crate::{Error, Result, Sound};

/// A sound being read.
pub(crate) trait Decode: Send {
    fn channels(&self) -> u16;
    fn sample_rate(&self) -> u32;
    /// Its length in frames, where the file says.
    fn frames(&self) -> Option<u64>;
    /// Reads up to `frames` frames onto the end of `out`, interleaved; how
    /// many it read, 0 once the sound ended.
    fn read(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize>;
    /// Reads on from `frame`.
    #[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
    fn seek(&mut self, frame: u64) -> Result<()>;
}

/// The frames a decoder is asked for at a time.
pub(crate) const BLOCK: usize = 4096;

#[cfg(any(target_vendor = "apple", target_os = "windows"))]
pub(crate) fn is_ogg(bytes: &[u8]) -> bool {
    bytes.starts_with(b"OggS")
}

/// A decoder for `bytes`.
pub(crate) fn open(bytes: Arc<[u8]>) -> Result<Box<dyn Decode>> {
    if crate::wav::is_wav(&bytes) {
        return Ok(Box::new(crate::wav::Reader::new(bytes)?));
    }
    #[cfg(any(target_vendor = "apple", target_os = "windows"))]
    if is_ogg(&bytes) {
        return Ok(Box::new(vorbis::Reader::new(bytes)?));
    }
    crate::imp::decoder(bytes)
}

/// All of what `decoder` reads.
pub(crate) fn whole(mut decoder: Box<dyn Decode>) -> Result<Sound> {
    let channels = decoder.channels().max(1);
    let mut samples = Vec::new();
    if let Some(frames) = decoder.frames() {
        let wanted = usize::try_from(frames)
            .unwrap_or(usize::MAX)
            .saturating_mul(usize::from(channels));
        // A length the file claims is only a hint: no more is set aside
        // than a minute at 48 kHz before any of it is read.
        samples.reserve(wanted.min(48_000 * 60 * usize::from(channels)));
    }
    while decoder.read(&mut samples, BLOCK)? > 0 {}
    if samples.is_empty() {
        return Err(Error::Format("no sound in it".into()));
    }
    Ok(Sound::from_samples(
        samples,
        channels,
        decoder.sample_rate(),
    ))
}

#[cfg(any(target_vendor = "apple", target_os = "windows"))]
mod vorbis {
    use std::io::Cursor;
    use std::sync::Arc;

    use lewton::inside_ogg::OggStreamReader;
    use lewton::samples::InterleavedSamples;

    use super::Decode;
    use crate::{Error, Result};

    /// Ogg Vorbis, read by `lewton`.
    pub(crate) struct Reader {
        bytes: Arc<[u8]>,
        stream: OggStreamReader<Cursor<Arc<[u8]>>>,
        /// Decoded and not yet read.
        left: Vec<f32>,
        taken: usize,
        /// Frames to drop after a seek, to reach the frame asked.
        skip: u64,
    }

    fn failed(error: lewton::VorbisError) -> Error {
        Error::Format(format!("an Ogg Vorbis file: {error}"))
    }

    impl Reader {
        pub(crate) fn new(bytes: Arc<[u8]>) -> Result<Reader> {
            let stream = OggStreamReader::new(Cursor::new(Arc::clone(&bytes))).map_err(failed)?;
            if stream.ident_hdr.audio_channels == 0 {
                return Err(Error::Format("an Ogg Vorbis file of no channels".into()));
            }
            Ok(Reader {
                bytes,
                stream,
                left: Vec::new(),
                taken: 0,
                skip: 0,
            })
        }
    }

    impl Decode for Reader {
        fn channels(&self) -> u16 {
            u16::from(self.stream.ident_hdr.audio_channels)
        }

        fn sample_rate(&self) -> u32 {
            self.stream.ident_hdr.audio_sample_rate
        }

        fn frames(&self) -> Option<u64> {
            None
        }

        fn read(&mut self, out: &mut Vec<f32>, frames: usize) -> Result<usize> {
            let channels = usize::from(self.channels());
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
                }
                match self
                    .stream
                    .read_dec_packet_generic::<InterleavedSamples<f32>>()
                    .map_err(failed)?
                {
                    Some(packet) => {
                        self.left = packet.samples;
                        self.taken = 0;
                    }
                    None => return Ok(0),
                }
            }
        }

        fn seek(&mut self, frame: u64) -> Result<()> {
            // From the start, dropping what comes before: plain, and exact.
            *self = Reader::new(Arc::clone(&self.bytes))?;
            self.skip = frame;
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads on after a seek from where the whole sound has that frame, or
    /// one either side of it, as GStreamer may land. A codec that overlaps
    /// its blocks, as AAC does, comes in a little off for its first block.
    /// Where only the start is `exact`, a seek elsewhere lands near.
    fn check_seek(name: &str, bytes: &'static [u8], exact: bool) {
        let whole = match open(Arc::from(bytes)).and_then(whole) {
            Ok(sound) => sound,
            // A platform without the decoder, as Linux without GStreamer.
            Err(Error::Format(said)) => return println!("{name}: {said}"),
            Err(error) => panic!("{name}: {error}"),
        };
        let mut decoder = open(Arc::from(bytes)).unwrap();
        let channels = usize::from(decoder.channels());
        for frame in [11_025, 2_000, 0, 15_000] {
            decoder.seek(frame).unwrap();
            if !exact && frame > 0 {
                let mut read = Vec::new();
                assert!(decoder.read(&mut read, BLOCK).unwrap() > 0, "{name}");
                continue;
            }
            let mut read = Vec::new();
            while read.len() < 4_000 * channels {
                assert!(decoder.read(&mut read, BLOCK).unwrap() > 0, "{name}");
            }
            let off = |lag: usize, range: std::ops::Range<usize>| {
                let from = (frame as usize + lag).saturating_sub(1) * channels;
                let range = range.start * channels..range.end * channels;
                let want = &whole.samples()[from + range.start..from + range.end];
                read[range]
                    .iter()
                    .zip(want)
                    .fold(0.0f32, |m, (a, b)| m.max((a - b).abs()))
            };
            let lag = (0..3)
                .min_by(|&a, &b| off(a, 2_048..4_000).total_cmp(&off(b, 2_048..4_000)))
                .unwrap();
            let (early, late) = (off(lag, 0..2_048), off(lag, 2_048..4_000));
            assert!(
                early < 0.1 && late < 0.002,
                "{name}: {early} and {late} off after seeking to {frame}"
            );
        }
        if exact {
            decoder.seek(whole.frames() as u64 - 100).unwrap();
            let mut rest = Vec::new();
            while decoder.read(&mut rest, BLOCK).unwrap() > 0 {}
            assert_eq!(rest.len(), 100 * channels, "{name}: the end");
        }
    }

    #[test]
    fn seeking_lands_on_the_frame() {
        // Android's MP3 extractor seeks by an estimate.
        let mp3 = !cfg!(target_os = "android");
        check_seek("MP3", include_bytes!("../tests/sounds/tone.mp3"), mp3);
        check_seek(
            "AAC in MP4",
            include_bytes!("../tests/sounds/tone.m4a"),
            true,
        );
        check_seek("ADTS", include_bytes!("../tests/sounds/tone.aac"), true);
        check_seek("FLAC", include_bytes!("../tests/sounds/tone.flac"), true);
        check_seek(
            "Ogg Vorbis",
            include_bytes!("../tests/sounds/tone.ogg"),
            true,
        );
    }
}
