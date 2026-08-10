//! SRTM height files: one degree square each, named for their south-west
//! corner (`N43E007.hgt`), holding 1201 × 1201 (3 arc-seconds) or 3601 ×
//! 3601 (1 arc-second) big-endian 16-bit heights in metres, rows from north
//! to south, -32768 where there is no data. Often shipped zipped.

use std::collections::HashMap;

use super::{ElevationError, ElevationSource};
use crate::geo::LonLat;

const VOID: i16 = -32768;

/// One SRTM tile.
#[derive(Clone, Debug)]
pub struct Hgt {
    lat: i32,
    lon: i32,
    size: usize,
    heights: Vec<i16>,
}

impl Hgt {
    /// The corner a file name says: `N43E007` → (43, 7), `S01W080` →
    /// (-1, -80).
    pub fn corner_from_name(name: &str) -> Option<(i32, i32)> {
        let base = name.rsplit(['/', '\\']).next()?;
        let b = base.as_bytes();
        if b.len() < 7 {
            return None;
        }
        let lat: i32 = base.get(1..3)?.parse().ok()?;
        let lon: i32 = base.get(4..7)?.parse().ok()?;
        let lat = match b[0].to_ascii_uppercase() {
            b'N' => lat,
            b'S' => -lat,
            _ => return None,
        };
        let lon = match b[3].to_ascii_uppercase() {
            b'E' => lon,
            b'W' => -lon,
            _ => return None,
        };
        Some((lat, lon))
    }

    /// A tile from the bytes of an `.hgt` file whose south-west corner is
    /// at `lat`, `lon`.
    pub fn from_bytes(lat: i32, lon: i32, bytes: &[u8]) -> Result<Hgt, ElevationError> {
        let samples = bytes.len() / 2;
        let size = match samples {
            1_442_401 => 1201,
            12_967_201 => 3601,
            n => {
                let s = (n as f64).sqrt() as usize;
                if s * s != n || s < 2 || !bytes.len().is_multiple_of(2) {
                    return Err(ElevationError::Format(
                        "an .hgt file holds a square of 16-bit samples",
                    ));
                }
                s
            }
        };
        let heights = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| i16::from_be_bytes(*c))
            .collect();
        Ok(Hgt {
            lat,
            lon,
            size,
            heights,
        })
    }

    /// A tile from a file: `.hgt`, or a `.zip` holding one, its corner
    /// taken from the name.
    pub fn open(path: impl AsRef<std::path::Path>) -> Result<Hgt, ElevationError> {
        let path = path.as_ref();
        let bytes = std::fs::read(path).map_err(ElevationError::Io)?;
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if bytes.starts_with(b"PK\x03\x04") {
            let (inner, data) = unzip_first(&bytes, ".hgt")?;
            let (lat, lon) = Hgt::corner_from_name(&inner)
                .or_else(|| Hgt::corner_from_name(name))
                .ok_or(ElevationError::Format(
                    "no N/S…E/W… corner in the file name",
                ))?;
            return Hgt::from_bytes(lat, lon, &data);
        }
        let (lat, lon) = Hgt::corner_from_name(name).ok_or(ElevationError::Format(
            "no N/S…E/W… corner in the file name",
        ))?;
        Hgt::from_bytes(lat, lon, &bytes)
    }

    pub fn corner(&self) -> (i32, i32) {
        (self.lat, self.lon)
    }

    /// Samples per side.
    pub fn size(&self) -> usize {
        self.size
    }

    fn at(&self, row: usize, col: usize) -> Option<f32> {
        let v = self.heights[row * self.size + col];
        (v != VOID).then_some(f32::from(v))
    }
}

impl ElevationSource for Hgt {
    /// Bilinear between the four samples around `p`, leaving out voids.
    fn elevation(&self, p: LonLat) -> Option<f32> {
        let n = (self.size - 1) as f64;
        let x = (p.lon - f64::from(self.lon)) * n;
        let y = (f64::from(self.lat) + 1.0 - p.lat) * n;
        if !(0.0..=n).contains(&x) || !(0.0..=n).contains(&y) {
            return None;
        }
        let (c0, r0) = (
            x.floor().min(n - 1.0) as usize,
            y.floor().min(n - 1.0) as usize,
        );
        let (fx, fy) = (x - c0 as f64, y - r0 as f64);
        let mut sum = 0.0;
        let mut weight = 0.0;
        for (r, c, w) in [
            (r0, c0, (1.0 - fx) * (1.0 - fy)),
            (r0, c0 + 1, fx * (1.0 - fy)),
            (r0 + 1, c0, (1.0 - fx) * fy),
            (r0 + 1, c0 + 1, fx * fy),
        ] {
            if let Some(h) = self.at(r, c) {
                sum += f64::from(h) * w;
                weight += w;
            }
        }
        (weight > 1e-9).then(|| (sum / weight) as f32)
    }
}

/// SRTM tiles by their corner.
#[derive(Clone, Debug, Default)]
pub struct HgtSet {
    tiles: HashMap<(i32, i32), Hgt>,
}

impl HgtSet {
    pub fn new() -> HgtSet {
        HgtSet::default()
    }

    pub fn insert(&mut self, tile: Hgt) {
        self.tiles.insert(tile.corner(), tile);
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// The tile names a polyline needs, as `N43E007`.
    pub fn names_for(points: &[LonLat]) -> Vec<String> {
        let mut out: Vec<(i32, i32)> = points
            .iter()
            .map(|p| (p.lat.floor() as i32, p.lon.floor() as i32))
            .collect();
        out.sort_unstable();
        out.dedup();
        out.into_iter()
            .map(|(lat, lon)| {
                format!(
                    "{}{:02}{}{:03}",
                    if lat < 0 { 'S' } else { 'N' },
                    lat.abs(),
                    if lon < 0 { 'W' } else { 'E' },
                    lon.abs()
                )
            })
            .collect()
    }
}

impl ElevationSource for HgtSet {
    fn elevation(&self, p: LonLat) -> Option<f32> {
        self.tiles
            .get(&(p.lat.floor() as i32, p.lon.floor() as i32))?
            .elevation(p)
    }
}

/// The name and contents of the first file in a zip archive whose name
/// ends with `suffix`.
fn unzip_first(zip: &[u8], suffix: &str) -> Result<(String, Vec<u8>), ElevationError> {
    let bad = ElevationError::Format;
    let u16_at = |at: usize| {
        zip.get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]) as usize)
    };
    let u32_at = |at: usize| {
        zip.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize)
    };
    // The end of central directory record, within the last 64 KiB.
    let from = zip.len().saturating_sub(65_557);
    let end = (from..zip.len().saturating_sub(21))
        .rev()
        .find(|&i| zip[i..i + 4] == [0x50, 0x4b, 0x05, 0x06])
        .ok_or(bad("not a zip archive"))?;
    let entries = u16_at(end + 10).ok_or(bad("zip directory"))?;
    let mut at = u32_at(end + 16).ok_or(bad("zip directory"))?;
    for _ in 0..entries {
        if u32_at(at) != Some(0x0201_4b50) {
            return Err(bad("zip directory entry"));
        }
        let method = u16_at(at + 10).ok_or(bad("zip entry"))?;
        let packed = u32_at(at + 20).ok_or(bad("zip entry"))?;
        let size = u32_at(at + 24).ok_or(bad("zip entry"))?;
        let name_len = u16_at(at + 28).ok_or(bad("zip entry"))?;
        let extra = u16_at(at + 30).ok_or(bad("zip entry"))?;
        let comment = u16_at(at + 32).ok_or(bad("zip entry"))?;
        let local = u32_at(at + 42).ok_or(bad("zip entry"))?;
        let name = String::from_utf8_lossy(
            zip.get(at + 46..at + 46 + name_len)
                .ok_or(bad("zip entry"))?,
        )
        .into_owned();
        at += 46 + name_len + extra + comment;
        if !name.to_ascii_lowercase().ends_with(suffix) {
            continue;
        }
        if u32_at(local) != Some(0x0403_4b50) {
            return Err(bad("zip local header"));
        }
        let start = local
            + 30
            + u16_at(local + 26).ok_or(bad("zip entry"))?
            + u16_at(local + 28).ok_or(bad("zip entry"))?;
        let data = zip
            .get(start..start + packed)
            .ok_or(bad("zip entry runs past the end"))?;
        let out = match method {
            0 => data.to_vec(),
            8 => miniz_oxide::inflate::decompress_to_vec_with_limit(data, size.max(1) * 2 + 1024)
                .map_err(|_| bad("zip entry does not inflate"))?,
            _ => {
                return Err(ElevationError::Unsupported(
                    "zip compression other than deflate",
                ));
            }
        };
        if out.len() != size {
            return Err(bad("zip entry has the wrong size"));
        }
        return Ok((name, out));
    }
    Err(bad("no .hgt file in the zip archive"))
}

#[cfg(test)]
pub(crate) fn synthetic(lat: i32, lon: i32, size: usize, f: impl Fn(f64, f64) -> i16) -> Vec<u8> {
    let mut out = Vec::with_capacity(size * size * 2);
    for row in 0..size {
        for col in 0..size {
            let plat = f64::from(lat) + 1.0 - row as f64 / (size - 1) as f64;
            let plon = f64::from(lon) + col as f64 / (size - 1) as f64;
            out.extend_from_slice(&f(plon, plat).to_be_bytes());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_say_corners() {
        assert_eq!(Hgt::corner_from_name("N43E007.hgt"), Some((43, 7)));
        assert_eq!(Hgt::corner_from_name("dir/S01W080.hgt"), Some((-1, -80)));
        assert_eq!(Hgt::corner_from_name("X43E007.hgt"), None);
        assert_eq!(
            HgtSet::names_for(&[LonLat::new(7.42, 43.73), LonLat::new(-0.5, -0.5)]),
            ["S01W001", "N43E007"]
        );
    }

    #[test]
    fn samples_interpolate_and_skip_voids() {
        // Height rises 1 m per 0.001° east; a void at the north-west corner.
        let bytes = synthetic(43, 7, 1201, |lon, lat| {
            if lon < 7.001 && lat > 43.999 {
                VOID
            } else {
                ((lon - 7.0) * 1000.0).round() as i16
            }
        });
        let hgt = Hgt::from_bytes(43, 7, &bytes).unwrap();
        assert_eq!(hgt.size(), 1201);
        let h = hgt.elevation(LonLat::new(7.4246, 43.7384)).unwrap();
        assert!((h - 424.6).abs() < 0.6, "{h}");
        assert_eq!(hgt.elevation(LonLat::new(8.5, 43.5)), None);
        assert_eq!(hgt.elevation(LonLat::new(7.0, 44.0)), None);
        let mut set = HgtSet::new();
        set.insert(hgt);
        assert!(set.elevation(LonLat::new(7.5, 43.5)).is_some());
        assert!(Hgt::from_bytes(43, 7, &[0; 7]).is_err());
    }

    #[test]
    fn zipped_files_open() {
        let bytes = synthetic(43, 7, 31, |lon, _| ((lon - 7.0) * 100.0) as i16);
        let packed = miniz_oxide::deflate::compress_to_vec(&bytes, 6);
        let name = b"N43E007.hgt";
        let mut zip = Vec::new();
        let local = zip.len() as u32;
        zip.extend_from_slice(&[0x50, 0x4b, 3, 4, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        zip.extend_from_slice(name);
        zip.extend_from_slice(&packed);
        let central = zip.len() as u32;
        zip.extend_from_slice(&[0x50, 0x4b, 1, 2, 20, 0, 20, 0, 0, 0, 8, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(&0u32.to_le_bytes());
        zip.extend_from_slice(&(packed.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        zip.extend_from_slice(&(name.len() as u16).to_le_bytes());
        zip.extend_from_slice(&[0; 12]);
        zip.extend_from_slice(&local.to_le_bytes());
        zip.extend_from_slice(name);
        let size = zip.len() as u32 - central;
        zip.extend_from_slice(&[0x50, 0x4b, 5, 6, 0, 0, 0, 0, 1, 0, 1, 0]);
        zip.extend_from_slice(&size.to_le_bytes());
        zip.extend_from_slice(&central.to_le_bytes());
        zip.extend_from_slice(&0u16.to_le_bytes());
        let (inner, data) = unzip_first(&zip, ".hgt").unwrap();
        assert_eq!(inner, "N43E007.hgt");
        assert_eq!(data, bytes);
    }
}
