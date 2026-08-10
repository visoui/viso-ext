//! The compressions tiles and archive directories come in: gzip and zlib
//! through deflate, Brotli and Zstandard, and the CRC-32 gzip carries.
//! Every decoder is pure Rust, so it builds for every platform, the web
//! included, and every one stops at the same expansion limit.

use std::io::Read;

use miniz_oxide::inflate::DecompressError;

use crate::{Error, Result};

/// The most a compressed tile or directory may expand to.
pub(crate) const INFLATE_LIMIT: usize = 256 << 20;

/// How tile data, or an archive's directories, are compressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Compression {
    /// The archive does not say.
    #[default]
    Unknown,
    None,
    Gzip,
    Brotli,
    Zstd,
}

impl Compression {
    pub(crate) fn from_pmtiles(byte: u8) -> Compression {
        match byte {
            1 => Compression::None,
            2 => Compression::Gzip,
            3 => Compression::Brotli,
            4 => Compression::Zstd,
            _ => Compression::Unknown,
        }
    }

    pub(crate) fn pmtiles(self) -> u8 {
        match self {
            Compression::Unknown => 0,
            Compression::None => 1,
            Compression::Gzip => 2,
            Compression::Brotli => 3,
            Compression::Zstd => 4,
        }
    }
}

/// Whether `data` starts like a gzip stream.
pub fn is_gzip(data: &[u8]) -> bool {
    data.len() >= 18 && data[0] == 0x1f && data[1] == 0x8b
}

/// Whether `data` starts like a Zstandard frame.
pub fn is_zstd(data: &[u8]) -> bool {
    data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd])
}

/// `data` decompressed as `compression` says; unknown data that looks like
/// gzip or Zstandard is unpacked, anything else is returned as it is
/// (Brotli has no signature to tell it by).
pub fn decompress(data: Vec<u8>, compression: Compression) -> Result<Vec<u8>> {
    match compression {
        Compression::None => Ok(data),
        Compression::Gzip => gunzip(&data),
        Compression::Brotli => unbrotli(&data),
        Compression::Zstd => unzstd(&data),
        Compression::Unknown if is_gzip(&data) => gunzip(&data),
        Compression::Unknown if is_zstd(&data) => unzstd(&data),
        Compression::Unknown => Ok(data),
    }
}

/// Reads `r` to its end, up to the expansion limit.
fn read_limited(mut r: impl Read, out: &mut Vec<u8>, what: &str) -> Result<()> {
    let room = (INFLATE_LIMIT + 1).saturating_sub(out.len()) as u64;
    r.by_ref()
        .take(room)
        .read_to_end(out)
        .map_err(|e| Error::format(format!("{what} stream: {e}")))?;
    if out.len() > INFLATE_LIMIT {
        return Err(Error::format(format!(
            "{what} stream expands past {} MiB",
            INFLATE_LIMIT >> 20
        )));
    }
    Ok(())
}

/// Unpacks a Brotli stream.
pub fn unbrotli(data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() * 4);
    read_limited(
        brotli_decompressor::Decompressor::new(data, 4096),
        &mut out,
        "brotli",
    )?;
    Ok(out)
}

/// Unpacks Zstandard frames, one after another, checking each one's
/// checksum where it has one.
pub fn unzstd(data: &[u8]) -> Result<Vec<u8>> {
    let mut source = data;
    let mut out = Vec::with_capacity(data.len() * 4);
    let mut decoder = ruzstd::decoding::FrameDecoder::new();
    while !source.is_empty() {
        let frame = ruzstd::decoding::StreamingDecoder::new_with_decoder(&mut source, &mut decoder)
            .map_err(|e| Error::format(format!("zstd frame: {e}")))?;
        read_limited(frame, &mut out, "zstd")?;
        if let Some(stored) = decoder.get_checksum_from_data()
            && Some(stored) != decoder.get_calculated_checksum()
        {
            return Err(Error::format("zstd frame fails its checksum"));
        }
    }
    Ok(out)
}

/// `data` compressed as `compression` says.
pub fn compress(data: &[u8], compression: Compression) -> Result<Vec<u8>> {
    match compression {
        Compression::None | Compression::Unknown => Ok(data.to_vec()),
        Compression::Gzip => Ok(gzip(data, 6)),
        other => Err(Error::Unsupported(format!("{other:?} compression"))),
    }
}

fn inflate_error(error: DecompressError) -> Error {
    Error::format(format!("deflate stream: {:?}", error.status))
}

/// Unpacks one gzip member, checking its length and CRC.
pub fn gunzip(data: &[u8]) -> Result<Vec<u8>> {
    if !is_gzip(data) || data[2] != 8 {
        return Err(Error::format("not a gzip stream"));
    }
    let flags = data[3];
    let mut at = 10usize;
    let need = |at: usize| {
        if at > data.len() {
            Err(Error::format("gzip header runs past the data"))
        } else {
            Ok(())
        }
    };
    if flags & 4 != 0 {
        need(at + 2)?;
        at += 2 + usize::from(u16::from_le_bytes([data[at], data[at + 1]]));
    }
    for flag in [8u8, 16] {
        if flags & flag != 0 {
            need(at)?;
            let end = data[at..]
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| Error::format("gzip header string unterminated"))?;
            at += end + 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    if at + 8 > data.len() {
        return Err(Error::format("gzip stream is truncated"));
    }
    let body = &data[at..data.len() - 8];
    let out = miniz_oxide::inflate::decompress_to_vec_with_limit(body, INFLATE_LIMIT)
        .map_err(inflate_error)?;
    let trailer = &data[data.len() - 8..];
    let crc = u32::from_le_bytes(trailer[0..4].try_into().unwrap());
    let size = u32::from_le_bytes(trailer[4..8].try_into().unwrap());
    if size != out.len() as u32 || crc != crc32(&out) {
        return Err(Error::format("gzip stream fails its check"));
    }
    Ok(out)
}

/// `data` as one gzip member at deflate `level` (0–10).
pub fn gzip(data: &[u8], level: u8) -> Vec<u8> {
    let body = miniz_oxide::deflate::compress_to_vec(data, level);
    let mut out = Vec::with_capacity(body.len() + 18);
    out.extend_from_slice(&[0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff]);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// Unpacks a zlib stream, as OSM PBF blobs carry.
pub fn unzlib(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(data, limit).map_err(inflate_error)
}

/// `data` as a zlib stream at deflate `level`.
pub fn zlib(data: &[u8], level: u8) -> Vec<u8> {
    miniz_oxide::deflate::compress_to_vec_zlib(data, level)
}

/// CRC-32 tables for eight bytes at a time: `CRC_TABLES[k][b]` is the CRC
/// of byte `b` followed by `k` zero bytes.
static CRC_TABLES: [[u32; 256]; 8] = {
    let mut tables = [[0u32; 256]; 8];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
            k += 1;
        }
        tables[0][i] = c;
        i += 1;
    }
    let mut t = 1;
    while t < 8 {
        let mut i = 0;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev >> 8) ^ tables[0][(prev & 0xff) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
};

/// The CRC-32 (IEEE) of `data`, eight bytes per step.
pub fn crc32(data: &[u8]) -> u32 {
    let t = &CRC_TABLES;
    let mut c = !0u32;
    let (chunks, rest) = data.as_chunks::<8>();
    for chunk in chunks {
        let lo = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]) ^ c;
        let hi = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        c = t[7][(lo & 0xff) as usize]
            ^ t[6][((lo >> 8) & 0xff) as usize]
            ^ t[5][((lo >> 16) & 0xff) as usize]
            ^ t[4][(lo >> 24) as usize]
            ^ t[3][(hi & 0xff) as usize]
            ^ t[2][((hi >> 8) & 0xff) as usize]
            ^ t[1][((hi >> 16) & 0xff) as usize]
            ^ t[0][(hi >> 24) as usize];
    }
    for &b in rest {
        c = t[0][((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
    }
    !c
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_matches_the_check_value() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        // Lengths around the eight-byte steps agree with a byte at a time.
        let data: Vec<u8> = (0..100u32).map(|i| (i * 37 + 11) as u8).collect();
        for len in 0..data.len() {
            let mut c = !0u32;
            for &b in &data[..len] {
                c = CRC_TABLES[0][((c ^ u32::from(b)) & 0xff) as usize] ^ (c >> 8);
            }
            assert_eq!(crc32(&data[..len]), !c);
        }
    }

    #[test]
    fn gzip_round_trips_and_detects() {
        let data = b"tile tile tile tile tile".repeat(50);
        let packed = gzip(&data, 6);
        assert!(is_gzip(&packed));
        assert_eq!(gunzip(&packed).unwrap(), data);
        assert_eq!(
            decompress(packed.clone(), Compression::Unknown).unwrap(),
            data
        );
        let mut broken = packed;
        let last = broken.len() - 5;
        broken[last] ^= 1;
        assert!(gunzip(&broken).is_err());
        assert_eq!(
            decompress(b"png".to_vec(), Compression::Unknown).unwrap(),
            b"png"
        );
    }

    /// "Brotli and Zstandard tiles\n" × 40, as the reference `zstd -19`
    /// encoder writes it, checksum included.
    const ZSTD_REFERENCE: &[u8] = &[
        0x28, 0xb5, 0x2f, 0xfd, 0x04, 0x68, 0x1d, 0x01, 0x00, 0xd8, 0x42, 0x72, 0x6f, 0x74, 0x6c,
        0x69, 0x20, 0x61, 0x6e, 0x64, 0x20, 0x5a, 0x73, 0x74, 0x61, 0x6e, 0x64, 0x61, 0x72, 0x64,
        0x20, 0x74, 0x69, 0x6c, 0x65, 0x73, 0x0a, 0x01, 0x00, 0x6b, 0xe0, 0xff, 0x1c, 0x03, 0x97,
        0x3a, 0x67, 0x8f,
    ];

    #[test]
    fn brotli_and_zstd_unpack() {
        let data = b"Brotli and Zstandard tiles\n".repeat(40);
        let mut packed = Vec::new();
        brotli::BrotliCompress(
            &mut &data[..],
            &mut packed,
            &brotli::enc::BrotliEncoderParams::default(),
        )
        .unwrap();
        assert!(packed.len() < data.len() / 4);
        assert_eq!(
            decompress(packed.clone(), Compression::Brotli).unwrap(),
            data
        );
        // Truncated or damaged streams fail, not pass short.
        assert!(unbrotli(&packed[..packed.len() / 2]).is_err());

        let z = ruzstd::encoding::compress_to_vec(
            &data[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        assert!(is_zstd(&z));
        assert_eq!(decompress(z.clone(), Compression::Zstd).unwrap(), data);
        assert_eq!(decompress(z.clone(), Compression::Unknown).unwrap(), data);
        // Two frames back to back are one stream.
        let mut two = z.clone();
        two.extend_from_slice(&z);
        assert_eq!(unzstd(&two).unwrap().len(), data.len() * 2);
        assert!(unzstd(&z[..z.len() - 3]).is_err());
        assert_eq!(unzstd(ZSTD_REFERENCE).unwrap(), data);
        let mut bad = ZSTD_REFERENCE.to_vec();
        let last = bad.len() - 1;
        bad[last] ^= 0x55;
        assert!(unzstd(&bad).is_err(), "the checksum is checked");
    }

    #[test]
    fn expansion_is_limited() {
        // 300 MiB of zeros packs into a few kilobytes.
        let zeros = vec![0u8; INFLATE_LIMIT + (44 << 20)];
        let z = ruzstd::encoding::compress_to_vec(
            &zeros[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        drop(zeros);
        assert!(z.len() < 1 << 20);
        assert!(unzstd(&z).is_err());
    }

    #[test]
    fn zlib_round_trips() {
        let data = b"osm osm osm".repeat(10);
        assert_eq!(unzlib(&zlib(&data, 6), 1 << 20).unwrap(), data);
    }
}
