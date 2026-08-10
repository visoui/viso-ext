//! Heights along a route, from SRTM `.hgt` files or terrain tiles, as a
//! profile: smoothed heights at even spacing, total ascent and descent,
//! and the grade.

mod hgt;
mod png;
mod terrain;

use std::fmt;

use crate::geo::LonLat;

pub use hgt::{Hgt, HgtSet};
pub use png::{Image, decode as decode_png, encode_rgb as encode_png_rgb};
pub use terrain::{TerrainEncoding, TerrainTile, TerrainTiles, tile_position};

/// Why elevation data could not be read.
#[derive(Debug)]
pub enum ElevationError {
    Io(std::io::Error),
    Format(&'static str),
    Unsupported(&'static str),
}

impl fmt::Display for ElevationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ElevationError::Io(e) => write!(f, "{e}"),
            ElevationError::Format(m) => write!(f, "bad elevation data: {m}"),
            ElevationError::Unsupported(m) => write!(f, "unsupported: {m}"),
        }
    }
}

impl std::error::Error for ElevationError {}

/// Anything that knows the height of the ground at a position, metres
/// above sea level.
pub trait ElevationSource {
    fn elevation(&self, p: LonLat) -> Option<f32>;
}

impl<F: Fn(LonLat) -> Option<f32>> ElevationSource for F {
    fn elevation(&self, p: LonLat) -> Option<f32> {
        self(p)
    }
}

/// One point of a profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfilePoint {
    /// Metres along the line.
    pub distance: f64,
    pub position: LonLat,
    /// Smoothed metres.
    pub elevation: f32,
    /// Percent; positive uphill.
    pub grade: f32,
    /// Whether the source had no height here and it was filled in.
    pub filled: bool,
}

/// Heights along a line.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ElevationProfile {
    pub points: Vec<ProfilePoint>,
    /// Metres climbed and descended, ignoring wobbles under the threshold.
    pub ascent: f64,
    pub descent: f64,
    pub min: f32,
    pub max: f32,
    /// How many samples had no data.
    pub missing: usize,
}

/// How a profile is taken.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileOptions {
    /// Metres between samples.
    pub spacing: f64,
    /// Metres the smoothing averages over.
    pub smoothing: f64,
    /// Climbs and drops smaller than this, metres, are not counted.
    pub threshold: f64,
    /// At most this many samples; the spacing grows for long lines.
    pub max_samples: usize,
}

impl Default for ProfileOptions {
    fn default() -> Self {
        ProfileOptions {
            spacing: 25.0,
            smoothing: 100.0,
            threshold: 3.0,
            max_samples: 4000,
        }
    }
}

/// The profile of `line` over `source`.
pub fn profile(
    line: &[LonLat],
    source: &(impl ElevationSource + ?Sized),
    options: &ProfileOptions,
) -> ElevationProfile {
    if line.is_empty() {
        return ElevationProfile::default();
    }
    let total: f64 = line.windows(2).map(|w| w[0].distance(w[1])).sum();
    let spacing = options
        .spacing
        .max(1.0)
        .max(total / options.max_samples.max(2) as f64);
    // Even spacing along the line.
    let count = (total / spacing).ceil() as usize + 1;
    let mut samples: Vec<(f64, LonLat)> = Vec::with_capacity(count);
    let mut seg = 0;
    let mut seg_start = 0.0;
    for k in 0..count {
        let d = (k as f64 * spacing).min(total);
        while seg + 1 < line.len() - 1 && seg_start + line[seg].distance(line[seg + 1]) < d {
            seg_start += line[seg].distance(line[seg + 1]);
            seg += 1;
        }
        let p = if line.len() == 1 {
            line[0]
        } else {
            let len = line[seg].distance(line[seg + 1]);
            line[seg].lerp(
                line[seg + 1],
                if len > 0.0 {
                    ((d - seg_start) / len).clamp(0.0, 1.0)
                } else {
                    0.0
                },
            )
        };
        samples.push((d, p));
    }
    let raw: Vec<Option<f32>> = samples.iter().map(|&(_, p)| source.elevation(p)).collect();
    let missing = raw.iter().filter(|h| h.is_none()).count();
    if missing == raw.len() {
        return ElevationProfile {
            missing,
            ..ElevationProfile::default()
        };
    }
    // Fill gaps by straight lines between known heights.
    let mut heights: Vec<f64> = vec![0.0; raw.len()];
    let known: Vec<usize> = (0..raw.len()).filter(|&i| raw[i].is_some()).collect();
    for (i, h) in heights.iter_mut().enumerate() {
        *h = match raw[i] {
            Some(v) => f64::from(v),
            None => {
                let after = known.partition_point(|&k| k < i);
                match (after.checked_sub(1).map(|a| known[a]), known.get(after)) {
                    (Some(a), Some(&b)) => {
                        let (ha, hb) = (f64::from(raw[a].unwrap()), f64::from(raw[b].unwrap()));
                        ha + (hb - ha) * (i - a) as f64 / (b - a) as f64
                    }
                    (Some(a), None) => f64::from(raw[a].unwrap()),
                    (None, Some(&b)) => f64::from(raw[b].unwrap()),
                    (None, None) => 0.0,
                }
            }
        };
    }
    // A median of three takes out single spikes; a moving average the
    // stair steps of gridded data.
    let median: Vec<f64> = (0..heights.len())
        .map(|i| {
            if i == 0 || i + 1 == heights.len() {
                heights[i]
            } else {
                let mut w = [heights[i - 1], heights[i], heights[i + 1]];
                w.sort_by(f64::total_cmp);
                w[1]
            }
        })
        .collect();
    let half = (options.smoothing / spacing / 2.0).round() as usize;
    let mut prefix = vec![0.0; median.len() + 1];
    for (i, h) in median.iter().enumerate() {
        prefix[i + 1] = prefix[i] + h;
    }
    let smooth: Vec<f64> = (0..median.len())
        .map(|i| {
            let lo = i.saturating_sub(half);
            let hi = (i + half + 1).min(median.len());
            (prefix[hi] - prefix[lo]) / (hi - lo) as f64
        })
        .collect();

    let (mut ascent, mut descent) = (0.0, 0.0);
    let mut reference = smooth[0];
    for &h in &smooth[1..] {
        if h - reference >= options.threshold {
            ascent += h - reference;
            reference = h;
        } else if reference - h >= options.threshold {
            descent += reference - h;
            reference = h;
        }
    }
    let n = smooth.len();
    let points: Vec<ProfilePoint> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(1), (i + 1).min(n - 1));
            let run = samples[b].0 - samples[a].0;
            let grade = if run > 0.0 {
                (smooth[b] - smooth[a]) / run * 100.0
            } else {
                0.0
            };
            ProfilePoint {
                distance: samples[i].0,
                position: samples[i].1,
                elevation: smooth[i] as f32,
                grade: grade as f32,
                filled: raw[i].is_none(),
            }
        })
        .collect();
    let min = points
        .iter()
        .map(|p| p.elevation)
        .fold(f32::INFINITY, f32::min);
    let max = points
        .iter()
        .map(|p| p.elevation)
        .fold(f32::NEG_INFINITY, f32::max);
    ElevationProfile {
        points,
        ascent,
        descent,
        min,
        max,
        missing,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hill_climbs_and_descends() {
        // 2 km east, a 100 m hill in the middle, with a spike and a hole.
        let start = LonLat::new(7.40, 43.73);
        let end = start.offset(90.0, 2000.0);
        let hill = |p: LonLat| -> Option<f32> {
            let d = start.distance(p);
            if (990.0..1010.0).contains(&d) {
                return None;
            }
            let h = 100.0 * (1.0 - ((d - 1000.0) / 1000.0).abs());
            if (499.0..=512.0).contains(&d) {
                return Some(h as f32 + 80.0);
            }
            Some(h as f32 + 50.0)
        };
        let p = profile(&[start, end], &hill, &ProfileOptions::default());
        assert!((p.points.last().unwrap().distance - 2000.0).abs() < 1.0);
        assert!((p.ascent - 100.0).abs() < 12.0, "{}", p.ascent);
        assert!((p.descent - 100.0).abs() < 12.0, "{}", p.descent);
        assert!(p.max < 152.0 && p.max > 135.0, "{}", p.max);
        assert!(p.missing >= 1);
        let early = p.points.iter().find(|q| q.distance > 300.0).unwrap();
        assert!((early.grade - 10.0).abs() < 1.0, "{}", early.grade);
        let none = |_: LonLat| None;
        assert!(
            profile(&[start, end], &none, &ProfileOptions::default())
                .points
                .is_empty()
        );
    }
}
