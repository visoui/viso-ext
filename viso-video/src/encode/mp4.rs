//! An MP4 file of one video track, written as its samples come: the file
//! type, then the media data as it is written, then the movie's index once
//! the last sample is in (so the file is complete only after
//! [`Mp4Writer::finish`]). Samples are H.264 or HEVC access units of
//! length-prefixed NAL units; their parameter sets go into the track's
//! decoder configuration (`avcC`, `hvcC`), not into the samples.

use std::fs::File;
use std::io::{BufWriter, Seek, SeekFrom, Write};
use std::path::Path;
use std::time::Duration;

use viso_media::Transfer;

use super::nal::{self, ParameterSets};
use crate::{Codec, VideoError};

/// The track's clock: ticks a second.
const TIMESCALE: u32 = 90_000;

/// The movie's clock.
const MOVIE_TIMESCALE: u32 = 1_000;

/// What the track holds.
#[derive(Debug, Clone, Copy)]
pub struct Track {
    pub codec: Codec,
    pub width: u32,
    pub height: u32,
    /// Bits a sample: 8, or 10.
    pub depth: u8,
    pub transfer: Transfer,
    /// The frame rate, for the last sample's duration.
    pub frame_rate: f64,
}

/// An MP4 file being written.
pub struct Mp4Writer {
    out: BufWriter<File>,
    track: Track,
    /// Where the media data box's size lies.
    mdat_at: u64,
    written: u64,
    sizes: Vec<u32>,
    offsets: Vec<u64>,
    ticks: Vec<u64>,
    sync: Vec<u32>,
    sets: Option<ParameterSets>,
}

fn io(e: std::io::Error) -> VideoError {
    VideoError::Encode(e.to_string())
}

/// A box of `kind` holding `body`.
fn boxed(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(body.len() + 8);
    out.extend_from_slice(&(body.len() as u32 + 8).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(body);
    out
}

/// A full box: `version`, `flags`, then `body`.
fn full(kind: &[u8; 4], version: u8, flags: u32, body: &[u8]) -> Vec<u8> {
    let mut b = Vec::with_capacity(body.len() + 4);
    b.push(version);
    b.extend_from_slice(&flags.to_be_bytes()[1..]);
    b.extend_from_slice(body);
    boxed(kind, &b)
}

/// The identity matrix boxes carry.
const MATRIX: [u32; 9] = [0x0001_0000, 0, 0, 0, 0x0001_0000, 0, 0, 0, 0x4000_0000];

fn matrix(out: &mut Vec<u8>) {
    for v in MATRIX {
        out.extend_from_slice(&v.to_be_bytes());
    }
}

impl Mp4Writer {
    /// Starts the file at `path` for `track`.
    pub fn create(path: &Path, track: Track) -> Result<Mp4Writer, VideoError> {
        let mut out = BufWriter::new(File::create(path).map_err(io)?);
        let brand: &[u8; 4] = match track.codec {
            Codec::Hevc => b"hvc1",
            _ => b"avc1",
        };
        let mut ftyp = Vec::new();
        ftyp.extend_from_slice(b"isom");
        ftyp.extend_from_slice(&512u32.to_be_bytes());
        for b in [b"isom", b"iso2", brand, b"mp41"] {
            ftyp.extend_from_slice(b);
        }
        let ftyp = boxed(b"ftyp", &ftyp);
        out.write_all(&ftyp).map_err(io)?;
        // The media data, its 64-bit size filled in at the end.
        out.write_all(&1u32.to_be_bytes()).map_err(io)?;
        out.write_all(b"mdat").map_err(io)?;
        out.write_all(&0u64.to_be_bytes()).map_err(io)?;
        let mdat_at = ftyp.len() as u64;
        Ok(Mp4Writer {
            out,
            track,
            mdat_at,
            written: mdat_at + 16,
            sizes: Vec::new(),
            offsets: Vec::new(),
            ticks: Vec::new(),
            sync: Vec::new(),
            sets: None,
        })
    }

    /// The samples written.
    pub fn samples(&self) -> usize {
        self.sizes.len()
    }

    /// Writes one access unit of length-prefixed NAL units shown at `pts`,
    /// `key` where a decoder can begin at it. Parameter sets in it are taken
    /// out for the track's configuration; one is needed before the first
    /// sample, in it or from [`set_parameter_sets`](Self::set_parameter_sets).
    pub fn write(&mut self, data: &[u8], pts: Duration, key: bool) -> Result<(), VideoError> {
        let codec = self.track.codec;
        if let Some(sets) = nal::parameter_sets(codec, nal::units(data)) {
            self.sets.get_or_insert(sets);
        }
        if self.sets.is_none() {
            return Err(VideoError::Encode(
                "a sample before the stream's parameter sets".into(),
            ));
        }
        let kept =
            nal::length_prefixed(nal::units(data).filter(|u| !nal::is_parameter_set(codec, u)));
        if kept.is_empty() {
            return Ok(());
        }
        let ticks = (pts.as_secs_f64() * f64::from(TIMESCALE)).round() as u64;
        if self.ticks.last().is_some_and(|&t| ticks <= t) {
            return Err(VideoError::Encode("samples out of order".into()));
        }
        self.out.write_all(&kept).map_err(io)?;
        self.offsets.push(self.written);
        self.sizes.push(kept.len() as u32);
        self.ticks.push(ticks);
        if key {
            self.sync.push(self.sizes.len() as u32);
        }
        self.written += kept.len() as u64;
        Ok(())
    }

    /// The stream's parameter sets, where its samples do not carry them.
    pub fn set_parameter_sets(&mut self, sets: ParameterSets) {
        self.sets.get_or_insert(sets);
    }

    /// Writes the index and closes the file.
    pub fn finish(mut self) -> Result<(), VideoError> {
        let Some(sets) = self.sets.clone() else {
            return Err(VideoError::Encode("no samples".into()));
        };
        let frame = (f64::from(TIMESCALE) / self.track.frame_rate.max(1.0)).round() as u32;
        let mut durations: Vec<u32> = self
            .ticks
            .windows(2)
            .map(|w| (w[1] - w[0]) as u32)
            .collect();
        durations.push(durations.last().copied().unwrap_or(frame.max(1)));
        let first = self.ticks.first().copied().unwrap_or(0);
        let total: u64 = durations.iter().map(|&d| u64::from(d)).sum::<u64>() + first;
        let moov = self.moov(&sets, &durations, first, total);
        self.out.write_all(&moov).map_err(io)?;
        let mdat_size = self.written - self.mdat_at;
        self.out.flush().map_err(io)?;
        let file = self.out.get_mut();
        file.seek(SeekFrom::Start(self.mdat_at + 8)).map_err(io)?;
        file.write_all(&mdat_size.to_be_bytes()).map_err(io)?;
        file.flush().map_err(io)?;
        Ok(())
    }

    fn moov(&self, sets: &ParameterSets, durations: &[u32], first: u64, total: u64) -> Vec<u8> {
        let t = self.track;
        let movie = total * u64::from(MOVIE_TIMESCALE) / u64::from(TIMESCALE);
        let mut mvhd = Vec::new();
        for v in [0u32, 0, MOVIE_TIMESCALE, movie as u32, 0x0001_0000] {
            mvhd.extend_from_slice(&v.to_be_bytes());
        }
        mvhd.extend_from_slice(&0x0100u16.to_be_bytes());
        mvhd.extend_from_slice(&[0; 10]);
        matrix(&mut mvhd);
        mvhd.extend_from_slice(&[0; 24]);
        mvhd.extend_from_slice(&2u32.to_be_bytes());
        let mvhd = full(b"mvhd", 0, 0, &mvhd);

        let mut tkhd = Vec::new();
        for v in [0u32, 0, 1, 0, movie as u32, 0, 0] {
            tkhd.extend_from_slice(&v.to_be_bytes());
        }
        tkhd.extend_from_slice(&[0; 8]); // layer, group, volume, reserved
        matrix(&mut tkhd);
        tkhd.extend_from_slice(&(t.width << 16).to_be_bytes());
        tkhd.extend_from_slice(&(t.height << 16).to_be_bytes());
        let tkhd = full(b"tkhd", 0, 3, &tkhd);

        // The first sample's start, where it does not start at zero.
        let edts = (first > 0).then(|| {
            let mut elst = Vec::new();
            elst.extend_from_slice(&1u32.to_be_bytes());
            elst.extend_from_slice(&(movie as u32).to_be_bytes());
            elst.extend_from_slice(&(first as u32).to_be_bytes());
            elst.extend_from_slice(&0x0001_0000u32.to_be_bytes());
            boxed(b"edts", &full(b"elst", 0, 0, &elst))
        });

        let mut mdhd = Vec::new();
        for v in [0u32, 0, TIMESCALE, total as u32] {
            mdhd.extend_from_slice(&v.to_be_bytes());
        }
        mdhd.extend_from_slice(&0x55c4u16.to_be_bytes()); // "und"
        mdhd.extend_from_slice(&[0, 0]);
        let mdhd = full(b"mdhd", 0, 0, &mdhd);
        let mut hdlr = vec![0u8; 4];
        hdlr.extend_from_slice(b"vide");
        hdlr.extend_from_slice(&[0; 12]);
        hdlr.extend_from_slice(b"VideoHandler\0");
        let hdlr = full(b"hdlr", 0, 0, &hdlr);

        let vmhd = full(b"vmhd", 0, 1, &[0; 8]);
        let dref = {
            let mut d = 1u32.to_be_bytes().to_vec();
            d.extend_from_slice(&full(b"url ", 0, 1, &[]));
            full(b"dref", 0, 0, &d)
        };
        let dinf = boxed(b"dinf", &dref);
        let stbl = self.stbl(sets, durations);
        let minf = boxed(b"minf", &[vmhd, dinf, stbl].concat());
        let mdia = boxed(b"mdia", &[mdhd, hdlr, minf].concat());
        let mut trak = tkhd;
        if let Some(e) = edts {
            trak.extend_from_slice(&e);
        }
        trak.extend_from_slice(&mdia);
        let trak = boxed(b"trak", &trak);
        boxed(b"moov", &[mvhd, trak].concat())
    }

    fn stbl(&self, sets: &ParameterSets, durations: &[u32]) -> Vec<u8> {
        let t = self.track;
        let mut entry = vec![0u8; 6];
        entry.extend_from_slice(&1u16.to_be_bytes());
        entry.extend_from_slice(&[0; 16]);
        entry.extend_from_slice(&(t.width as u16).to_be_bytes());
        entry.extend_from_slice(&(t.height as u16).to_be_bytes());
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        entry.extend_from_slice(&0x0048_0000u32.to_be_bytes());
        entry.extend_from_slice(&[0; 4]);
        entry.extend_from_slice(&1u16.to_be_bytes());
        entry.extend_from_slice(&[0; 32]);
        entry.extend_from_slice(&0x0018u16.to_be_bytes());
        entry.extend_from_slice(&0xffffu16.to_be_bytes());
        let (kind, config) = match t.codec {
            Codec::Hevc => (b"hvc1", boxed(b"hvcC", &nal::hevc_config(sets, t.depth))),
            _ => (b"avc1", boxed(b"avcC", &nal::avc_config(sets))),
        };
        entry.extend_from_slice(&config);
        // The picture's color: BT.709, or BT.2020 under PQ or HLG.
        let (primaries, transfer, matrix): (u16, u16, u16) = match t.transfer {
            Transfer::Pq => (9, 16, 9),
            Transfer::Hlg => (9, 18, 9),
            Transfer::Sdr => (1, 1, 1),
        };
        let mut colr = b"nclx".to_vec();
        for v in [primaries, transfer, matrix] {
            colr.extend_from_slice(&v.to_be_bytes());
        }
        colr.push(0); // studio range
        entry.extend_from_slice(&boxed(b"colr", &colr));
        let mut stsd = 1u32.to_be_bytes().to_vec();
        stsd.extend_from_slice(&boxed(kind, &entry));
        let stsd = full(b"stsd", 0, 0, &stsd);

        let mut runs: Vec<(u32, u32)> = Vec::new();
        for &d in durations {
            match runs.last_mut() {
                Some((n, dur)) if *dur == d => *n += 1,
                _ => runs.push((1, d)),
            }
        }
        let mut stts = (runs.len() as u32).to_be_bytes().to_vec();
        for (n, d) in runs {
            stts.extend_from_slice(&n.to_be_bytes());
            stts.extend_from_slice(&d.to_be_bytes());
        }
        let stts = full(b"stts", 0, 0, &stts);
        let mut stss = (self.sync.len() as u32).to_be_bytes().to_vec();
        for s in &self.sync {
            stss.extend_from_slice(&s.to_be_bytes());
        }
        let stss = full(b"stss", 0, 0, &stss);
        let mut stsc = 1u32.to_be_bytes().to_vec();
        for v in [1u32, 1, 1] {
            stsc.extend_from_slice(&v.to_be_bytes());
        }
        let stsc = full(b"stsc", 0, 0, &stsc);
        let mut stsz = 0u32.to_be_bytes().to_vec();
        stsz.extend_from_slice(&(self.sizes.len() as u32).to_be_bytes());
        for s in &self.sizes {
            stsz.extend_from_slice(&s.to_be_bytes());
        }
        let stsz = full(b"stsz", 0, 0, &stsz);
        let mut co64 = (self.offsets.len() as u32).to_be_bytes().to_vec();
        for o in &self.offsets {
            co64.extend_from_slice(&o.to_be_bytes());
        }
        let co64 = full(b"co64", 0, 0, &co64);
        boxed(b"stbl", &[stsd, stts, stss, stsc, stsz, co64].concat())
    }
}
