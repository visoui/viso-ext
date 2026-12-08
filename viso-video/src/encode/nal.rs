//! H.264 and HEVC bitstream pieces the muxer and the streams need: NAL units
//! in length-prefixed (MP4) and start-code (Annex B) framing, the decoder
//! configuration records (`avcC`, `hvcC`) built from a stream's parameter
//! sets, and the picture size and transfer a sequence parameter set gives.

use viso_media::Transfer;

use crate::Codec;

/// A stream's parameter sets: HEVC's video parameter set, then the sequence
/// and picture ones, each one NAL unit without framing. An AV1 stream's is
/// its sequence header OBU (with its size), in `sps`, the others empty. A
/// VP8 stream has none: its keyframes' start code and size stand in, in
/// `sps`, so a new size starts a decoder over as new sets do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParameterSets {
    pub vps: Option<Vec<u8>>,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

impl ParameterSets {
    /// The parameter sets an Annex B access unit holds (start codes before
    /// its NAL units, as a network receiver puts one together), where all
    /// the codec needs are there: the SPS and PPS, and HEVC's VPS.
    pub fn from_annex_b(codec: Codec, data: &[u8]) -> Option<ParameterSets> {
        parameter_sets(codec, split_annex_b(data))
    }

    /// The sequence header an AV1 temporal unit `data` holds, where it
    /// does.
    pub fn from_obus(data: &[u8]) -> Option<ParameterSets> {
        Some(ParameterSets {
            vps: None,
            sps: super::obu::sequence_header(data)?,
            pps: Vec::new(),
        })
    }

    /// The start code and size a VP8 keyframe `data` begins with, where it
    /// is one.
    pub fn from_vp8(data: &[u8]) -> Option<ParameterSets> {
        Some(ParameterSets {
            vps: None,
            sps: crate::decode::vp8::keyframe_header(data)?,
            pps: Vec::new(),
        })
    }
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
        .filter_map(|(k, &s)| {
            let mut end = starts.get(k + 1).map_or(data.len(), |&n| n - 3);
            // A NAL unit never ends in a zero byte: zeros before a start
            // code belong to it (a four-byte one), those at the end are
            // the stream's trailing ones.
            while end > s && data[end - 1] == 0 {
                end -= 1;
            }
            (end > s).then(|| &data[s..end])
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

/// Whether a unit of `codec` is an access unit delimiter.
#[cfg_attr(not(target_vendor = "apple"), allow(dead_code))]
pub fn is_delimiter(codec: Codec, unit: &[u8]) -> bool {
    match codec {
        Codec::Hevc => unit_type(codec, unit) == 35,
        _ => unit_type(codec, unit) == 9,
    }
}

/// Whether a unit of `codec` starts a picture a decoder can begin at.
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

/// A reader of a bitstream's bits and Exp-Golomb codes; `None` past its
/// end.
/// A reader of bits, the first of each byte its highest.
pub struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

impl Bits<'_> {
    pub fn new(data: &[u8]) -> Bits<'_> {
        Bits { data, at: 0 }
    }

    pub fn bit(&mut self) -> Option<u32> {
        let byte = self.data.get(self.at / 8)?;
        let shift = 7 - self.at % 8;
        self.at += 1;
        Some(u32::from((byte >> shift) & 1))
    }

    /// `n` bits, at most 32, the first the highest.
    pub fn bits(&mut self, n: u32) -> Option<u32> {
        (0..n).try_fold(0u32, |v, _| Some((v << 1) | self.bit()?))
    }

    pub fn skip(&mut self, n: usize) -> Option<()> {
        self.at += n;
        (self.at <= self.data.len() * 8).then_some(())
    }

    pub fn flag(&mut self) -> Option<bool> {
        Some(self.bit()? == 1)
    }

    pub fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u64 << zeros) - 1 + u64::from(self.bits(zeros)?)) as u32)
    }

    fn se(&mut self) -> Option<i32> {
        let k = self.ue()?;
        Some(if k & 1 == 1 {
            (k / 2 + 1) as i32
        } else {
            -((k / 2) as i32)
        })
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
        let (chroma, luma, chroma_depth) = (|| {
            b.ue()?; // seq_parameter_set_id
            let chroma = b.ue()?;
            if chroma == 3 {
                b.bit()?;
            }
            Some((chroma, b.ue()?, b.ue()?))
        })()
        .unwrap_or((1, 0, 0));
        out.push(0xfc | (chroma as u8 & 3));
        out.push(0xf8 | (luma as u8 & 7));
        out.push(0xf8 | (chroma_depth as u8 & 7));
        out.push(0);
    }
    out
}

/// What a sequence parameter set says of the pictures it heads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sequence {
    /// The picture's size as shown: the coded size less its cropping.
    pub width: u32,
    pub height: u32,
    /// PQ or HLG where the colour description names it, else SDR.
    pub transfer: Transfer,
}

/// What the sequence parameter set `sps` (a NAL unit of `codec`, without
/// framing; AV1's sequence header OBU; a VP8 keyframe's start code and
/// size) says; `None` where it is not one or does not parse.
pub fn sequence(codec: Codec, sps: &[u8]) -> Option<Sequence> {
    match codec {
        Codec::Av1 => return super::obu::sequence(sps),
        Codec::Vp8 => return crate::decode::vp8::sequence(sps),
        _ => {}
    }
    let rbsp = rbsp(sps);
    match codec {
        Codec::H264 if unit_type(codec, sps) == 7 => avc_sequence(&rbsp),
        Codec::Hevc if unit_type(codec, sps) == 33 => hevc_sequence(&rbsp),
        _ => None,
    }
}

/// The largest side a picture is taken to have.
const LARGEST: u64 = 1 << 16;

/// A coded size less its cropping, `unit_x` and `unit_y` samples a crop
/// step; `None` where nothing is left or it is past belief.
fn cropped(coded: (u64, u64), crop: [u32; 4], unit_x: u64, unit_y: u64) -> Option<(u32, u32)> {
    let [left, right, top, bottom] = crop.map(u64::from);
    let w = coded.0.checked_sub(unit_x * (left + right))?;
    let h = coded.1.checked_sub(unit_y * (top + bottom))?;
    (w > 0 && h > 0 && w <= LARGEST && h <= LARGEST).then_some((w as u32, h as u32))
}

/// An H.264 SPS's size and transfer, from its RBSP (NAL header included).
fn avc_sequence(rbsp: &[u8]) -> Option<Sequence> {
    let mut b = Bits { data: rbsp, at: 8 };
    let profile = b.bits(8)?;
    b.skip(16)?; // constraint flags, level_idc
    b.ue()?; // seq_parameter_set_id
    let (mut chroma, mut separate) = (1, false);
    if matches!(
        profile,
        100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135
    ) {
        chroma = b.ue()?;
        if chroma == 3 {
            separate = b.flag()?;
        }
        b.ue()?; // bit_depth_luma_minus8
        b.ue()?; // bit_depth_chroma_minus8
        b.bit()?; // qpprime_y_zero_transform_bypass_flag
        if b.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if b.flag()? {
                    // A scaling list's deltas, to its end or its first
                    // zero scale.
                    let (mut last, mut next) = (8i64, 8i64);
                    for _ in 0..if i < 6 { 16 } else { 64 } {
                        if next != 0 {
                            next = (last + i64::from(b.se()?)).rem_euclid(256);
                        }
                        if next != 0 {
                            last = next;
                        }
                    }
                }
            }
        }
    }
    b.ue()?; // log2_max_frame_num_minus4
    match b.ue()? {
        0 => {
            b.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            b.bit()?; // delta_pic_order_always_zero_flag
            b.se()?; // offset_for_non_ref_pic
            b.se()?; // offset_for_top_to_bottom_field
            for _ in 0..b.ue()? {
                b.se()?; // offset_for_ref_frame
            }
        }
        _ => {}
    }
    b.ue()?; // max_num_ref_frames
    b.bit()?; // gaps_in_frame_num_value_allowed_flag
    let mbs_wide = u64::from(b.ue()?) + 1;
    let map_units_high = u64::from(b.ue()?) + 1;
    let frame_mbs_only = b.flag()?;
    if !frame_mbs_only {
        b.bit()?; // mb_adaptive_frame_field_flag
    }
    b.bit()?; // direct_8x8_inference_flag
    // Where pictures may be fields, a map unit is two macroblocks, one
    // over the other, and so is a crop step.
    let fields = if frame_mbs_only { 1 } else { 2 };
    let coded = (mbs_wide * 16, map_units_high * 16 * fields);
    let crop = if b.flag()? {
        [b.ue()?, b.ue()?, b.ue()?, b.ue()?]
    } else {
        [0; 4]
    };
    // Cropped in chroma samples; luma ones where there is no chroma
    // array (monochrome, or the colour planes coded apart).
    let (sub_w, sub_h) = match (separate, chroma) {
        (false, 1) => (2, 2),
        (false, 2) => (2, 1),
        _ => (1, 1),
    };
    let (width, height) = cropped(coded, crop, sub_w, sub_h * fields)?;
    let transfer = if b.flag().unwrap_or(false) {
        vui_transfer(&mut b).unwrap_or(Transfer::Sdr)
    } else {
        Transfer::Sdr
    };
    Some(Sequence {
        width,
        height,
        transfer,
    })
}

/// An HEVC SPS's size and transfer, from its RBSP (NAL header included).
fn hevc_sequence(rbsp: &[u8]) -> Option<Sequence> {
    let mut b = Bits { data: rbsp, at: 16 };
    b.skip(4)?; // sps_video_parameter_set_id
    let sub_layers = b.bits(3)? as usize; // sps_max_sub_layers_minus1
    b.skip(1)?; // sps_temporal_id_nesting_flag
    // The general profile, tier and level, then each sub-layer's where
    // present.
    b.skip(96)?;
    let mut present = [(false, false); 7];
    for p in present.iter_mut().take(sub_layers) {
        *p = (b.flag()?, b.flag()?);
    }
    if sub_layers > 0 {
        b.skip(2 * (8 - sub_layers))?;
    }
    for &(profile, level) in present.iter().take(sub_layers) {
        if profile {
            b.skip(88)?;
        }
        if level {
            b.skip(8)?;
        }
    }
    b.ue()?; // sps_seq_parameter_set_id
    let chroma = b.ue()?;
    let separate = chroma == 3 && b.flag()?;
    let coded = (u64::from(b.ue()?), u64::from(b.ue()?));
    let crop = if b.flag()? {
        [b.ue()?, b.ue()?, b.ue()?, b.ue()?]
    } else {
        [0; 4]
    };
    let (sub_w, sub_h) = match (separate, chroma) {
        (false, 1) => (2, 2),
        (false, 2) => (2, 1),
        _ => (1, 1),
    };
    let (width, height) = cropped(coded, crop, sub_w, sub_h)?;
    let transfer = hevc_transfer(&mut b, sub_layers).unwrap_or(Transfer::Sdr);
    Some(Sequence {
        width,
        height,
        transfer,
    })
}

/// The transfer an HEVC SPS's VUI names, read on from its bit depths.
fn hevc_transfer(b: &mut Bits<'_>, sub_layers: usize) -> Option<Transfer> {
    b.ue()?; // bit_depth_luma_minus8
    b.ue()?; // bit_depth_chroma_minus8
    let poc_bits = b.ue()? as usize + 4;
    let first = if b.flag()? { 0 } else { sub_layers };
    for _ in first..=sub_layers {
        b.ue()?; // sps_max_dec_pic_buffering_minus1
        b.ue()?; // sps_max_num_reorder_pics
        b.ue()?; // sps_max_latency_increase_plus1
    }
    for _ in 0..6 {
        b.ue()?; // block sizes and transform hierarchy depths
    }
    if b.flag()? && b.flag()? {
        // scaling_list_data()
        for size in 0..4 {
            for _ in (0..6).step_by(if size == 3 { 3 } else { 1 }) {
                if !b.flag()? {
                    b.ue()?; // scaling_list_pred_matrix_id_delta
                    continue;
                }
                if size > 1 {
                    b.se()?; // scaling_list_dc_coef_minus8
                }
                for _ in 0..(1 << (4 + (size << 1))).min(64) {
                    b.se()?;
                }
            }
        }
    }
    b.skip(2)?; // amp_enabled_flag, sample_adaptive_offset_enabled_flag
    if b.flag()? {
        b.skip(8)?; // the PCM sample depths
        b.ue()?;
        b.ue()?;
        b.skip(1)?;
    }
    let sets = b.ue()? as usize;
    if sets > 64 {
        return None;
    }
    // Each short-term reference set, as the POC deltas of its pictures
    // before and after: a set predicted from the one before reads a flag
    // pair for each of that one's pictures.
    let mut deltas: Vec<(Vec<i64>, Vec<i64>)> = Vec::with_capacity(sets);
    for i in 0..sets {
        let set = if i > 0 && b.flag()? {
            let sign = b.flag()?;
            let step = i64::from(b.ue()?) + 1;
            let step = if sign { -step } else { step };
            let (before, after) = &deltas[i - 1];
            let n = before.len() + after.len();
            let mut kept = Vec::with_capacity(n + 1);
            for _ in 0..=n {
                let used = b.flag()?;
                kept.push(used || b.flag()?);
            }
            // The reference's pictures, then the reference picture itself
            // (at the step), each moved by the step, those kept; one
            // landing on this picture drops out. Each side comes nearest
            // first, as the derivation orders them.
            let moved: Vec<i64> = before
                .iter()
                .chain(after)
                .map(|d| d + step)
                .chain([step])
                .zip(&kept)
                .filter_map(|(d, k)| k.then_some(d))
                .collect();
            let mut before: Vec<i64> = moved.iter().copied().filter(|d| *d < 0).collect();
            let mut after: Vec<i64> = moved.iter().copied().filter(|d| *d > 0).collect();
            before.sort_unstable_by(|a, b| b.cmp(a));
            after.sort_unstable();
            (before, after)
        } else {
            let (negative, positive) = (b.ue()?, b.ue()?);
            if negative > 16 || positive > 16 {
                return None;
            }
            let mut side = |count: u32, sign: i64| -> Option<Vec<i64>> {
                let mut at = 0i64;
                (0..count)
                    .map(|_| {
                        at += sign * (i64::from(b.ue()?) + 1); // delta_poc_minus1
                        b.bit()?; // used_by_curr_pic_flag
                        Some(at)
                    })
                    .collect()
            };
            let before = side(negative, -1)?;
            (before, side(positive, 1)?)
        };
        if set.0.len() + set.1.len() > 32 {
            return None;
        }
        deltas.push(set);
    }
    if b.flag()? {
        let long = b.ue()?;
        if long > 32 {
            return None;
        }
        for _ in 0..long {
            b.skip(poc_bits + 1)?;
        }
    }
    b.skip(2)?; // sps_temporal_mvp_enabled_flag, strong_intra_smoothing_enabled_flag
    if b.flag()? {
        vui_transfer(b)
    } else {
        Some(Transfer::Sdr)
    }
}

/// The transfer a VUI's colour description names (H.264 and HEVC begin
/// theirs alike): PQ, HLG, or SDR for any other or none.
fn vui_transfer(b: &mut Bits<'_>) -> Option<Transfer> {
    if b.flag()? && b.bits(8)? == 255 {
        b.skip(32)?; // sar_width, sar_height
    }
    if b.flag()? {
        b.bit()?; // overscan_appropriate_flag
    }
    if b.flag()? {
        b.skip(4)?; // video_format, video_full_range_flag
        if b.flag()? {
            b.skip(8)?; // colour_primaries
            return Some(match b.bits(8)? {
                16 => Transfer::Pq,
                18 => Transfer::Hlg,
                _ => Transfer::Sdr,
            });
        }
    }
    Some(Transfer::Sdr)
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

    #[test]
    fn annex_b_splits_at_either_start_code_and_drops_trailing_zeros() {
        let stream = [
            0, 0, 0, 1, 0x67, 1, 2, // four-byte start code
            0, 0, 1, 0x68, 3, // three-byte
            0, 0, 0, 0, 1, 0x65, 0, 0, 3, 0, 4, // leading zeros, an escape
            0, 0, // trailing zeros
        ];
        assert_eq!(
            split_annex_b(&stream),
            [&[0x67, 1, 2][..], &[0x68, 3], &[0x65, 0, 0, 3, 0, 4]]
        );
        assert!(split_annex_b(&[0, 0, 1, 0, 0, 0, 1]).is_empty());
        assert!(split_annex_b(&[0x65, 1, 2]).is_empty());
    }

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
            .collect()
    }

    /// Sequence parameter sets, each with the size and transfer `ffprobe`
    /// and FFmpeg's header parser read from it.
    const KNOWN: &[(Codec, &str, u32, u32, Transfer)] = &[
        // x264, High: 1920×1088 coded, the last eight rows cropped.
        (
            Codec::H264,
            "67640028acd940780227e5c044000003000400000300f03c60c658",
            1920,
            1080,
            Transfer::Sdr,
        ),
        // x264, interlaced: field macroblock pairs, cropped by two rows
        // of four.
        (
            Codec::H264,
            "67640028acd94078044fde0220000003002000000783e2c5b2c0",
            1920,
            1080,
            Transfer::Sdr,
        ),
        // x264, High 4:4:4 Predictive: cropped in luma rows.
        (
            Codec::H264,
            "67f40028919b280f0044fc4e0220000003002000000781e30632c0",
            1920,
            1080,
            Transfer::Sdr,
        ),
        // x264, Constrained Baseline.
        (
            Codec::H264,
            "6742c01ed900a02ff970110000030001000003003c0f162e48",
            640,
            360,
            Transfer::Sdr,
        ),
        // High, with scaling lists (one ending early, one the default, one
        // of 64), cropped left and right as well as below, an extended
        // aspect ratio and a PQ colour description.
        (
            Codec::H264,
            "67640028ad9470e0807c70404064200e50889405400b720200b80a8016e404\
             017015002dc80802e02a005b901005c05400b720200b80a8016e404017015\
             002dc80802e02a005b901005c05400b720200b80a8016e404017015002dc8\
             0802e02a005b901005c05400b7236501e0089d9e5ffc0010000ed424402408",
            1904,
            1080,
            Transfer::Pq,
        ),
        // x265, Main.
        (
            Codec::Hevc,
            "420101016000000300900000030000030078a003c08010e596566924caf0168080000003008000000f04",
            1920,
            1080,
            Transfer::Sdr,
        ),
        // x265 at 638×358: 640×360 coded, a conformance window off it.
        (
            Codec::Hevc,
            "42010101600000030090000003000003003fa005020169d565959a4932bc05a020000003002000000303c1",
            638,
            358,
            Transfer::Sdr,
        ),
        // x265, Main 10, HLG.
        (
            Codec::Hevc,
            "42010102200000030090000003000003005da00280802d1365959a4932bc05a848904820000003002000000303c1",
            1280,
            720,
            Transfer::Hlg,
        ),
        // x265, Main 10, PQ, scaling lists on at their defaults.
        (
            Codec::Hevc,
            "420101022000000300900000030000030078a003c08010e4d96566924e5780b5091009040000030004000003007820",
            1920,
            1080,
            Transfer::Pq,
        ),
        // Main 10 with a sub-layer, scaling lists of every size, PCM,
        // five short-term reference sets (four predicted, two of them from
        // a set one of whose pictures lands on the picture itself), two
        // long-term pictures and an HLG colour description; 1280×736
        // coded, windowed to 1272×720.
        (
            Codec::Hevc,
            "42010301600000030090000003000003005dc00001600000030090000003000003005aa00280802e1c\
             b12d96572bc9225b4e42a7215390a92492492639390a9c854e42a7215390a9c854e42a7215390a9c\
             854e42a72153912498e4e42a7215390a9c854e42a7215390a9c854e42a7215390a9c854e4eef4335\
             ad69d1ddf76070ad350912090080",
            1272,
            720,
            Transfer::Hlg,
        ),
    ];

    #[test]
    fn known_sequence_parameter_sets_give_their_size_and_transfer() {
        for &(codec, sps, width, height, transfer) in KNOWN {
            let sps = hex(sps);
            assert_eq!(
                sequence(codec, &sps),
                Some(Sequence {
                    width,
                    height,
                    transfer
                }),
                "{codec:?} {width}×{height}"
            );
            // A set of the other codec, or cut short, is not read as one.
            let other = if codec == Codec::Hevc {
                Codec::H264
            } else {
                Codec::Hevc
            };
            assert_eq!(sequence(other, &sps), None);
            for n in 0..sps.len() {
                let _ = sequence(codec, &sps[..n]);
            }
        }
    }

    #[test]
    fn a_sequence_parameter_set_that_overruns_is_refused_without_a_panic() {
        // An H.264 header, then Exp-Golomb codes that never end.
        assert_eq!(sequence(Codec::H264, &[0x67, 100, 0, 40, 0, 0, 0, 0]), None);
        // Noise behind each codec's header.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        for _ in 0..2000 {
            let bytes: Vec<u8> = (0..24)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 7;
                    seed ^= seed << 17;
                    seed as u8
                })
                .collect();
            for (codec, header) in [(Codec::H264, &[0x67u8][..]), (Codec::Hevc, &[0x42, 0x01])] {
                let sps: Vec<u8> = header.iter().chain(&bytes).copied().collect();
                if let Some(s) = sequence(codec, &sps) {
                    assert!(s.width > 0 && s.height > 0);
                }
            }
        }
    }

    #[test]
    fn an_access_unit_gives_its_sets_and_a_packet_of_its_units() {
        let (sps, pps) = (
            hex("67640028acd940780227e5c044000003000400000300f03c60c658"),
            hex("68ebe3cb22c0"),
        );
        let idr = [0x65u8, 0x88, 0x84, 0, 0, 3, 1];
        let mut au = Vec::new();
        for unit in [&[0x09u8, 0xf0][..], &sps, &pps, &idr] {
            au.extend_from_slice(&[0, 0, 0, 1]);
            au.extend_from_slice(unit);
        }
        let sets = ParameterSets::from_annex_b(Codec::H264, &au).expect("both sets");
        assert_eq!((&sets.sps, &sets.pps, &sets.vps), (&sps, &pps, &None));
        // HEVC wants its VPS too.
        assert_eq!(ParameterSets::from_annex_b(Codec::Hevc, &au), None);
        let at = std::time::Duration::from_millis(40);
        let packet = crate::Packet::from_annex_b(Codec::H264, &au, at);
        assert!(packet.keyframe);
        assert_eq!(packet.pts, at);
        assert_eq!(packet.units().count(), 4);
        assert_eq!(packet.units().last(), Some(&idr[..]));
        let slice = [0x41u8, 0x9a, 2];
        let p = crate::Packet::from_annex_b(Codec::H264, &[0, 0, 1, 0x41, 0x9a, 2], at);
        assert!(!p.keyframe);
        assert_eq!(p.units().collect::<Vec<_>>(), [&slice[..]]);
        assert_eq!(
            ParameterSets::from_annex_b(Codec::H264, &[0, 0, 1, 0x41, 0x9a, 2]),
            None
        );
    }
}
