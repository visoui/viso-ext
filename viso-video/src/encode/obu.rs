//! AV1's open bitstream units, as streams carry them: each OBU behind its
//! header and its size (the low-overhead format MP4 samples, RTP payloads
//! put back together, and encoders' packets use), a temporal unit's OBUs
//! one after another.

use viso_media::Transfer;

use super::nal::{Bits, Sequence};

pub const SEQUENCE_HEADER: u8 = 1;
pub const TEMPORAL_DELIMITER: u8 = 2;
pub const FRAME_HEADER: u8 = 3;
pub const FRAME: u8 = 6;
pub const TILE_LIST: u8 = 8;
pub const PADDING: u8 = 15;

/// One OBU of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Obu<'a> {
    pub kind: u8,
    /// Its header: one byte, two with its extension, the size flag as it
    /// came.
    pub header: &'a [u8],
    pub payload: &'a [u8],
}

/// A LEB128 number at the start of `data`, and the bytes it took.
fn leb128(data: &[u8]) -> Option<(usize, usize)> {
    let mut value = 0u64;
    for (i, byte) in data.iter().take(8).enumerate() {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte & 0x80 == 0 {
            return Some((usize::try_from(value).ok()?, i + 1));
        }
    }
    None
}

fn put_leb128(out: &mut Vec<u8>, mut value: usize) {
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(byte);
            return;
        }
        out.push(byte | 0x80);
    }
}

/// The OBUs of `data`, up to one that does not parse. An OBU without its
/// size runs to the end.
pub fn obus(data: &[u8]) -> impl Iterator<Item = Obu<'_>> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let rest = data.get(at..).filter(|r| !r.is_empty())?;
        let first = rest[0];
        if first & 0x80 != 0 {
            return None;
        }
        let head = if first & 0x04 != 0 { 2 } else { 1 };
        let header = rest.get(..head)?;
        let (payload, used) = if first & 0x02 != 0 {
            let (size, n) = leb128(&rest[head..])?;
            (rest.get(head + n..head + n + size)?, head + n + size)
        } else {
            (&rest[head..], rest.len())
        };
        at += used;
        Some(Obu {
            kind: (first >> 3) & 0x0f,
            header,
            payload,
        })
    })
}

/// Writes `obu` behind its header with its size.
pub fn put(out: &mut Vec<u8>, obu: &Obu<'_>) {
    out.push(obu.header[0] | 0x02);
    out.extend_from_slice(&obu.header[1..]);
    put_leb128(out, obu.payload.len());
    out.extend_from_slice(obu.payload);
}

/// `data`'s OBUs as a decoder takes a temporal unit: each with its size,
/// the temporal delimiter, padding and tile lists left out.
pub fn temporal_unit(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 8);
    for obu in obus(data) {
        if !matches!(obu.kind, TEMPORAL_DELIMITER | PADDING | TILE_LIST) {
            put(&mut out, &obu);
        }
    }
    out
}

/// The sequence header among `data`'s OBUs, as an OBU with its size.
pub fn sequence_header(data: &[u8]) -> Option<Vec<u8>> {
    let obu = obus(data).find(|o| o.kind == SEQUENCE_HEADER)?;
    let mut out = Vec::with_capacity(obu.payload.len() + 3);
    put(&mut out, &obu);
    Some(out)
}

/// Whether the temporal unit `data` begins a coded video sequence: its
/// sequence header there, its first frame a key frame shown.
pub fn is_key(data: &[u8]) -> bool {
    let mut header = None;
    for obu in obus(data) {
        match obu.kind {
            SEQUENCE_HEADER => header = Header::parse(obu.payload),
            FRAME | FRAME_HEADER => {
                let Some(header) = header else {
                    return false;
                };
                if header.reduced {
                    return true;
                }
                let mut b = Bits::new(obu.payload);
                // show_existing_frame, then frame_type: KEY_FRAME is 0.
                return b.bits(3) == Some(0);
            }
            _ => {}
        }
    }
    false
}

/// What an AV1 sequence header says, as far as a stream's description
/// needs it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub profile: u8,
    pub level: u8,
    pub tier: u8,
    pub reduced: bool,
    pub width: u32,
    pub height: u32,
    pub depth: u8,
    pub monochrome: bool,
    pub subsampling: (u8, u8),
    pub chroma_position: u8,
    pub transfer: Transfer,
}

impl Header {
    /// The sequence header OBU's payload `payload`, parsed.
    pub fn parse(payload: &[u8]) -> Option<Header> {
        let mut b = Bits::new(payload);
        let profile = b.bits(3)? as u8;
        b.bit()?; // still_picture
        let reduced = b.flag()?;
        let (level, tier);
        if reduced {
            level = b.bits(5)? as u8;
            tier = 0;
        } else {
            let mut delay_bits = 0;
            let mut decoder_model = false;
            if b.flag()? {
                b.skip(64)?; // num_units_in_display_tick, time_scale
                if b.flag()? {
                    b.ue()?; // num_ticks_per_picture_minus_1
                }
                decoder_model = b.flag()?;
                if decoder_model {
                    delay_bits = b.bits(5)? + 1;
                    b.skip(32 + 5 + 5)?;
                }
            }
            let initial_delay = b.flag()?;
            let points = b.bits(5)? + 1;
            let (mut first_level, mut first_tier) = (0, 0);
            for i in 0..points {
                b.skip(12)?; // operating_point_idc
                let level = b.bits(5)? as u8;
                let tier = if level > 7 { b.bit()? as u8 } else { 0 };
                if i == 0 {
                    (first_level, first_tier) = (level, tier);
                }
                if decoder_model && b.flag()? {
                    b.skip(delay_bits as usize * 2 + 1)?;
                }
                if initial_delay && b.flag()? {
                    b.skip(4)?;
                }
            }
            (level, tier) = (first_level, first_tier);
        }
        let width_bits = b.bits(4)? + 1;
        let height_bits = b.bits(4)? + 1;
        let width = b.bits(width_bits)? + 1;
        let height = b.bits(height_bits)? + 1;
        if !reduced && b.flag()? {
            b.skip(7)?; // the frame id lengths
        }
        b.skip(3)?; // 128×128 superblocks, filter intra, intra edge filter
        if !reduced {
            b.skip(4)?; // interintra, masked compound, warped motion, dual filter
            let order_hint = b.flag()?;
            if order_hint {
                b.skip(2)?;
            }
            let screen_content = if b.flag()? { 2 } else { b.bit()? };
            if screen_content > 0 && !b.flag()? {
                b.skip(1)?; // seq_force_integer_mv
            }
            if order_hint {
                b.skip(3)?;
            }
        }
        b.skip(3)?; // superres, cdef, restoration
        let high = b.flag()?;
        let depth = match (profile, high) {
            (2, true) => {
                if b.flag()? {
                    12
                } else {
                    10
                }
            }
            (_, true) => 10,
            _ => 8,
        };
        let monochrome = profile != 1 && b.flag()?;
        let (mut primaries, mut transfer, mut matrix) = (2, 2, 2);
        if b.flag()? {
            primaries = b.bits(8)?;
            transfer = b.bits(8)?;
            matrix = b.bits(8)?;
        }
        let (subsampling, chroma_position) = if monochrome {
            ((1, 1), 0)
        } else if primaries == 1 && transfer == 13 && matrix == 0 {
            ((0, 0), 0)
        } else {
            b.bit()?; // color_range
            let subsampling = match profile {
                0 => (1, 1),
                1 => (0, 0),
                _ if depth == 12 => {
                    let x = b.bit()? as u8;
                    (x, if x == 1 { b.bit()? as u8 } else { 0 })
                }
                _ => (1, 0),
            };
            let position = if subsampling == (1, 1) {
                b.bits(2)? as u8
            } else {
                0
            };
            (subsampling, position)
        };
        Some(Header {
            profile,
            level,
            tier,
            reduced,
            width,
            height,
            depth,
            monochrome,
            subsampling,
            chroma_position,
            transfer: match transfer {
                16 => Transfer::Pq,
                18 => Transfer::Hlg,
                _ => Transfer::Sdr,
            },
        })
    }
}

/// The header the sequence header OBU `obu` (with its size, as
/// [`sequence_header`] gives it) holds.
pub fn header(obu: &[u8]) -> Option<Header> {
    let first = obus(obu).next().filter(|o| o.kind == SEQUENCE_HEADER)?;
    Header::parse(first.payload)
}

/// What the sequence header OBU `obu` says of the pictures it heads.
pub fn sequence(obu: &[u8]) -> Option<Sequence> {
    let header = header(obu)?;
    Some(Sequence {
        width: header.width,
        height: header.height,
        transfer: header.transfer,
    })
}

/// The AV1 decoder configuration record (`av1C`) of the sequence header
/// OBU `obu`, the OBU itself its configuration.
#[cfg_attr(
    not(any(
        target_vendor = "apple",
        target_os = "android",
        target_os = "linux",
        test
    )),
    allow(dead_code)
)]
pub fn av1_config(obu: &[u8]) -> Option<Vec<u8>> {
    let h = header(obu)?;
    let mut out = vec![
        0x81,
        (h.profile << 5) | (h.level & 0x1f),
        (h.tier << 7)
            | (u8::from(h.depth > 8) << 6)
            | (u8::from(h.depth == 12) << 5)
            | (u8::from(h.monochrome) << 4)
            | (h.subsampling.0 << 3)
            | (h.subsampling.1 << 2)
            | (h.chroma_position & 3),
        0,
    ];
    out.extend_from_slice(obu);
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 320×180 8-bit 4:2:0 sequence header, as an encoder writes it.
    fn sequence_obu() -> Vec<u8> {
        // seq_profile 0, still 0, reduced 0, timing 0, initial delay 0,
        // one operating point (idc 0, level 8 → tier 0), width and
        // height in 9 and 8 bits, no frame ids, the tools, color config.
        let mut bits = String::new();
        let mut put = |value: u32, n: u32| {
            for i in (0..n).rev() {
                bits.push(if value >> i & 1 == 1 { '1' } else { '0' });
            }
        };
        put(0, 3);
        put(0, 1);
        put(0, 1);
        put(0, 1); // timing_info_present_flag
        put(0, 1); // initial_display_delay_present_flag
        put(0, 5); // operating_points_cnt_minus_1
        put(0, 12);
        put(8, 5);
        put(0, 1); // seq_tier
        put(8, 4); // frame_width_bits_minus_1
        put(7, 4); // frame_height_bits_minus_1
        put(319, 9);
        put(179, 8);
        put(0, 1); // frame_id_numbers_present_flag
        put(0, 3);
        put(0, 4);
        put(1, 1); // enable_order_hint
        put(0, 2);
        put(1, 1); // seq_choose_screen_content_tools
        put(1, 1); // seq_choose_integer_mv
        put(6, 3); // order_hint_bits_minus_1
        put(0, 3);
        put(0, 1); // high_bitdepth
        put(0, 1); // mono_chrome
        put(1, 1); // color_description_present_flag
        put(1, 8);
        put(1, 8);
        put(1, 8);
        put(0, 1); // color_range
        put(0, 2); // chroma_sample_position
        put(0, 1); // separate_uv_delta_q
        put(0, 1); // film_grain_params_present
        put(1, 1); // trailing one
        while !bits.len().is_multiple_of(8) {
            bits.push('0');
        }
        let payload: Vec<u8> = bits
            .as_bytes()
            .chunks(8)
            .map(|c| u8::from_str_radix(std::str::from_utf8(c).unwrap(), 2).unwrap())
            .collect();
        let mut out = vec![0x0a];
        put_leb128(&mut out, payload.len());
        out.extend_from_slice(&payload);
        out
    }

    #[test]
    fn a_sequence_header_gives_the_size_and_the_record() {
        let obu = sequence_obu();
        let h = header(&obu).unwrap();
        assert_eq!((h.width, h.height, h.depth), (320, 180, 8));
        assert_eq!((h.profile, h.level, h.tier), (0, 8, 0));
        assert_eq!(h.subsampling, (1, 1));
        assert_eq!(h.transfer, Transfer::Sdr);
        let record = av1_config(&obu).unwrap();
        assert_eq!(&record[..4], &[0x81, 0x08, 0x0c, 0]);
        assert_eq!(&record[4..], obu);
    }

    #[test]
    fn a_temporal_unit_loses_its_delimiter_and_keeps_its_sizes() {
        let sequence = sequence_obu();
        // A delimiter, the header, then a key frame without its size.
        let mut unit = vec![0x12, 0x00];
        unit.extend_from_slice(&sequence);
        unit.extend_from_slice(&[0x30, 0x10, 0xaa]);
        assert!(is_key(&unit));
        let cleaned = temporal_unit(&unit);
        let kinds: Vec<u8> = obus(&cleaned).map(|o| o.kind).collect();
        assert_eq!(kinds, [SEQUENCE_HEADER, FRAME]);
        assert!(cleaned.ends_with(&[0x32, 0x02, 0x10, 0xaa]));
        assert_eq!(sequence_header(&cleaned).unwrap(), sequence);
        // An inter frame (frame_type 1) begins nothing.
        let mut inter = sequence.clone();
        inter.extend_from_slice(&[0x32, 0x01, 0x20]);
        assert!(!is_key(&inter));
        assert!(!is_key(&[0x32, 0x01, 0x00]));
    }
}
