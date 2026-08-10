//! H.264 and HEVC bitstream pieces the muxer and the streams need: NAL units
//! in length-prefixed (MP4) and start-code (Annex B) framing, and the
//! decoder configuration records (`avcC`, `hvcC`) built from a stream's
//! parameter sets.

use crate::Codec;

/// A stream's parameter sets: HEVC's video parameter set, then the sequence
/// and picture ones, each one NAL unit without framing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParameterSets {
    pub vps: Option<Vec<u8>>,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

/// The NAL units of `data`, each behind its four-byte big-endian length.
pub fn units(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    let mut at = 0usize;
    std::iter::from_fn(move || {
        let head = data.get(at..at + 4)?;
        let n = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        let unit = data.get(at + 4..at + 4 + n)?;
        at += 4 + n;
        Some(unit)
    })
}

/// `data`'s length-prefixed NAL units behind start codes instead, the
/// parameter sets first where given (a stream a receiver can join at a key
/// frame).
pub fn annex_b(data: &[u8], sets: Option<&ParameterSets>) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut put = |unit: &[u8]| {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.extend_from_slice(unit);
    };
    if let Some(s) = sets {
        if let Some(vps) = &s.vps {
            put(vps);
        }
        put(&s.sps);
        put(&s.pps);
    }
    for unit in units(data) {
        put(unit);
    }
    out
}

/// The NAL units of an Annex B stream (three- or four-byte start codes).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn split_annex_b(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    starts
        .iter()
        .enumerate()
        .map(|(k, &s)| {
            let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
            // A four-byte start code's leading zero belongs to it.
            while end > s && data[end - 1] == 0 && k + 1 < starts.len() {
                end -= 1;
            }
            &data[s..end]
        })
        .collect()
}

/// `units` behind four-byte lengths.
pub fn length_prefixed<'a>(units: impl IntoIterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for u in units {
        out.extend_from_slice(&(u.len() as u32).to_be_bytes());
        out.extend_from_slice(u);
    }
    out
}

/// The type of a NAL unit of `codec`.
pub fn unit_type(codec: Codec, unit: &[u8]) -> u8 {
    match (codec, unit.first()) {
        (Codec::Hevc, Some(b)) => (b >> 1) & 0x3f,
        (_, Some(b)) => b & 0x1f,
        (_, None) => 0,
    }
}

/// Whether a unit of `codec` is a parameter set.
pub fn is_parameter_set(codec: Codec, unit: &[u8]) -> bool {
    match codec {
        Codec::Hevc => matches!(unit_type(codec, unit), 32..=34),
        _ => matches!(unit_type(codec, unit), 7 | 8),
    }
}

/// Whether a unit of `codec` starts a picture a decoder can begin at.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn is_key(codec: Codec, unit: &[u8]) -> bool {
    match codec {
        Codec::Hevc => matches!(unit_type(codec, unit), 16..=21),
        _ => unit_type(codec, unit) == 5,
    }
}

/// The parameter sets among `units`, where they are all there.
pub fn parameter_sets<'a>(
    codec: Codec,
    units: impl IntoIterator<Item = &'a [u8]>,
) -> Option<ParameterSets> {
    let mut sets = ParameterSets::default();
    let (mut sps, mut pps) = (false, false);
    for u in units {
        match (codec, unit_type(codec, u)) {
            (Codec::Hevc, 32) => sets.vps = Some(u.to_vec()),
            (Codec::Hevc, 33) | (Codec::H264, 7) => {
                sets.sps = u.to_vec();
                sps = true;
            }
            (Codec::Hevc, 34) | (Codec::H264, 8) => {
                sets.pps = u.to_vec();
                pps = true;
            }
            _ => {}
        }
    }
    (sps && pps && (codec != Codec::Hevc || sets.vps.is_some())).then_some(sets)
}

/// `unit` without its emulation-prevention bytes (`00 00 03`).
fn rbsp(unit: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for &b in unit {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// A reader of a bitstream's bits and Exp-Golomb codes.
struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> u32 {
        let b = self
            .data
            .get(self.at / 8)
            .map_or(0, |b| (b >> (7 - self.at % 8)) & 1);
        self.at += 1;
        u32::from(b)
    }

    fn bits(&mut self, n: u32) -> u32 {
        (0..n).fold(0, |v, _| (v << 1) | self.bit())
    }

    fn ue(&mut self) -> u32 {
        let mut zeros = 0;
        while self.bit() == 0 && zeros < 32 {
            zeros += 1;
        }
        (1u32 << zeros) - 1 + self.bits(zeros)
    }
}

/// The H.264 decoder configuration record (`avcC`) of `sets`.
pub fn avc_config(sets: &ParameterSets) -> Vec<u8> {
    let sps = &sets.sps;
    let profile = sps.get(1).copied().unwrap_or(100);
    let mut out = vec![
        1,
        profile,
        sps.get(2).copied().unwrap_or(0),
        sps.get(3).copied().unwrap_or(40),
        0xff, // four-byte lengths
        0xe1, // one sequence parameter set
    ];
    out.extend_from_slice(&(sps.len() as u16).to_be_bytes());
    out.extend_from_slice(sps);
    out.push(1);
    out.extend_from_slice(&(sets.pps.len() as u16).to_be_bytes());
    out.extend_from_slice(&sets.pps);
    // The high profiles carry their chroma format and depths too.
    if matches!(profile, 100 | 110 | 122 | 144) {
        let rbsp = rbsp(sps);
        let mut b = Bits {
            data: &rbsp,
            at: 32,
        };
        b.ue(); // seq_parameter_set_id
        let chroma = b.ue();
        if chroma == 3 {
            b.bit();
        }
        let luma = b.ue();
        let chroma_depth = b.ue();
        out.push(0xfc | (chroma as u8 & 3));
        out.push(0xf8 | (luma as u8 & 7));
        out.push(0xf8 | (chroma_depth as u8 & 7));
        out.push(0);
    }
    out
}

/// The HEVC decoder configuration record (`hvcC`) of `sets`, its samples
/// `depth` bits deep.
pub fn hevc_config(sets: &ParameterSets, depth: u8) -> Vec<u8> {
    // The profile, tier and level follow the SPS's two-byte header and its
    // first byte of ids.
    let sps = rbsp(&sets.sps);
    let ptl = sps.get(3..15).unwrap_or(&[0; 12]);
    let mut out = Vec::with_capacity(64);
    out.push(1);
    out.extend_from_slice(ptl); // space/tier/profile, 4 compat, 6 constraint, level
    out.extend_from_slice(&[0xf0, 0x00]); // min_spatial_segmentation 0
    out.push(0xfc); // parallelism unknown
    out.push(0xfc | 1); // 4:2:0
    out.push(0xf8 | (depth - 8));
    out.push(0xf8 | (depth - 8));
    out.extend_from_slice(&[0, 0]); // average frame rate unknown
    // constant rate unknown, one temporal layer, nested, four-byte lengths
    out.push((1 << 3) | (1 << 2) | 3);
    let arrays: Vec<(u8, &[u8])> = sets
        .vps
        .iter()
        .map(|v| (32u8, v.as_slice()))
        .chain([(33u8, sets.sps.as_slice()), (34u8, sets.pps.as_slice())])
        .collect();
    out.push(arrays.len() as u8);
    for (kind, unit) in arrays {
        out.push(0x80 | kind); // complete
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&(unit.len() as u16).to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_converts_both_ways() {
        let a = [0x67u8, 1, 2, 3];
        let b = [0x68u8, 4];
        let c = [0x65u8, 0, 0, 0, 9];
        let lp = length_prefixed([&a[..], &b[..], &c[..]]);
        assert_eq!(units(&lp).collect::<Vec<_>>(), [&a[..], &b[..], &c[..]]);
        let ab = annex_b(&lp, None);
        assert_eq!(split_annex_b(&ab), [&a[..], &b[..], &c[..]]);
        let sets = parameter_sets(Codec::H264, units(&lp)).expect("both sets");
        assert_eq!((sets.sps.as_slice(), sets.pps.as_slice()), (&a[..], &b[..]));
        assert!(is_key(Codec::H264, &c));
        assert!(!is_key(Codec::Hevc, &c));
        // HEVC: IDR_W_RADL is type 19.
        assert!(is_key(Codec::Hevc, &[19 << 1, 1]));
        assert!(is_parameter_set(Codec::Hevc, &[33 << 1, 1]));
    }

    #[test]
    fn emulation_prevention_is_removed() {
        assert_eq!(rbsp(&[0, 0, 3, 1, 0, 0, 3, 0]), [0, 0, 1, 0, 0, 0]);
    }
}
