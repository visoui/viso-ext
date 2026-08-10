//! Terrain tiles: web-mercator PNG tiles whose colours encode heights,
//! as Terrarium (`(R × 256 + G + B / 256) − 32768`) or Mapbox terrain-RGB
//! (`−10000 + (R × 65536 + G × 256 + B) × 0.1`).

use std::collections::HashMap;

use super::png;
use super::{ElevationError, ElevationSource};
use crate::geo::LonLat;

/// How a tile's colours encode heights.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TerrainEncoding {
    Terrarium,
    Mapbox,
}

impl TerrainEncoding {
    #[inline]
    pub fn height(self, [r, g, b, _]: [u8; 4]) -> f32 {
        let (r, g, b) = (f32::from(r), f32::from(g), f32::from(b));
        match self {
            TerrainEncoding::Terrarium => r * 256.0 + g + b / 256.0 - 32768.0,
            TerrainEncoding::Mapbox => -10000.0 + (r * 65536.0 + g * 256.0 + b) * 0.1,
        }
    }
}

/// The tile column and row holding `p` at zoom `z`, and where in it, 0 to 1.
pub fn tile_position(p: LonLat, z: u8) -> (u32, u32, f64, f64) {
    let n = f64::from(1u32 << z);
    let lat = p.lat.clamp(-85.051_128_78, 85.051_128_78).to_radians();
    let x = (p.lon + 180.0) / 360.0 * n;
    let y = (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0 * n;
    let (tx, ty) = (x.floor().clamp(0.0, n - 1.0), y.floor().clamp(0.0, n - 1.0));
    (tx as u32, ty as u32, x - tx, y - ty)
}

/// One decoded terrain tile.
#[derive(Clone, Debug)]
pub struct TerrainTile {
    pub z: u8,
    pub x: u32,
    pub y: u32,
    size: usize,
    heights: Vec<f32>,
}

impl TerrainTile {
    /// Decodes the PNG of tile `z/x/y`.
    pub fn decode(
        z: u8,
        x: u32,
        y: u32,
        png_bytes: &[u8],
        encoding: TerrainEncoding,
    ) -> Result<TerrainTile, ElevationError> {
        let img = png::decode(png_bytes)?;
        if img.width != img.height {
            return Err(ElevationError::Format("terrain tiles are square"));
        }
        let heights = img
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .map(|px| {
                if px[3] == 0 {
                    f32::NAN
                } else {
                    encoding.height(*px)
                }
            })
            .collect();
        Ok(TerrainTile {
            z,
            x,
            y,
            size: img.width,
            heights,
        })
    }

    /// Pixels per side.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The height at `fx`, `fy` within the tile (0 to 1 from its top
    /// left), bilinear between pixel centres.
    pub fn sample(&self, fx: f64, fy: f64) -> Option<f32> {
        let n = self.size as f64;
        let px = (fx * n - 0.5).clamp(0.0, n - 1.0);
        let py = (fy * n - 0.5).clamp(0.0, n - 1.0);
        let (x0, y0) = (px.floor() as usize, py.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.size - 1), (y0 + 1).min(self.size - 1));
        let (tx, ty) = (px - x0 as f64, py - y0 as f64);
        let mut sum = 0.0;
        let mut weight = 0.0;
        for (x, y, w) in [
            (x0, y0, (1.0 - tx) * (1.0 - ty)),
            (x1, y0, tx * (1.0 - ty)),
            (x0, y1, (1.0 - tx) * ty),
            (x1, y1, tx * ty),
        ] {
            let h = self.heights[y * self.size + x];
            if h.is_finite() {
                sum += f64::from(h) * w;
                weight += w;
            }
        }
        (weight > 1e-9).then(|| (sum / weight) as f32)
    }
}

/// Terrain tiles of one zoom.
#[derive(Clone, Debug)]
pub struct TerrainTiles {
    zoom: u8,
    tiles: HashMap<(u32, u32), TerrainTile>,
}

impl TerrainTiles {
    pub fn new(zoom: u8) -> TerrainTiles {
        TerrainTiles {
            zoom,
            tiles: HashMap::new(),
        }
    }

    pub fn zoom(&self) -> u8 {
        self.zoom
    }

    /// Adds a tile; tiles of other zooms are refused.
    pub fn insert(&mut self, tile: TerrainTile) -> bool {
        if tile.z != self.zoom {
            return false;
        }
        self.tiles.insert((tile.x, tile.y), tile);
        true
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// The tiles a polyline crosses at `zoom`, as `(z, x, y)`, densified
    /// so that no tile between two far-apart points is missed.
    pub fn tiles_for(points: &[LonLat], zoom: u8) -> Vec<(u8, u32, u32)> {
        let mut out = Vec::new();
        let tile_metres = 40_075_016.0 / f64::from(1u32 << zoom) * 0.25;
        for w in points.windows(2) {
            let steps = (w[0].distance(w[1]) / tile_metres).ceil().max(1.0) as usize;
            for k in 0..=steps {
                let (x, y, _, _) = tile_position(w[0].lerp(w[1], k as f64 / steps as f64), zoom);
                out.push((zoom, x, y));
            }
        }
        if let [p] = points {
            let (x, y, _, _) = tile_position(*p, zoom);
            out.push((zoom, x, y));
        }
        out.sort_unstable();
        out.dedup();
        out
    }
}

impl ElevationSource for TerrainTiles {
    fn elevation(&self, p: LonLat) -> Option<f32> {
        let (x, y, fx, fy) = tile_position(p, self.zoom);
        self.tiles.get(&(x, y))?.sample(fx, fy)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A Terrarium tile whose height is `f` of the position.
    pub(crate) fn tile(z: u8, x: u32, y: u32, f: impl Fn(LonLat) -> f64) -> Vec<u8> {
        let size = 64;
        let n = f64::from(1u32 << z);
        let mut rgb = Vec::with_capacity(size * size * 3);
        for py in 0..size {
            for px in 0..size {
                let gx = f64::from(x) + (px as f64 + 0.5) / size as f64;
                let gy = f64::from(y) + (py as f64 + 0.5) / size as f64;
                let lon = gx / n * 360.0 - 180.0;
                let lat = (std::f64::consts::PI * (1.0 - 2.0 * gy / n))
                    .sinh()
                    .atan()
                    .to_degrees();
                let v = f(LonLat::new(lon, lat)) + 32768.0;
                let r = (v / 256.0).floor();
                let g = (v - r * 256.0).floor();
                let b = ((v - r * 256.0 - g) * 256.0).floor();
                rgb.extend_from_slice(&[r as u8, g as u8, b as u8]);
            }
        }
        png::encode_rgb(size, size, &rgb)
    }

    #[test]
    fn encodings_decode() {
        assert_eq!(TerrainEncoding::Terrarium.height([128, 0, 0, 255]), 0.0);
        assert_eq!(
            TerrainEncoding::Terrarium.height([129, 44, 128, 255]),
            300.5
        );
        assert!((TerrainEncoding::Mapbox.height([1, 134, 160, 255]) - 0.0).abs() < 1e-3);
    }

    #[test]
    fn tiles_sample_heights() {
        let monaco = LonLat::new(7.4246, 43.7384);
        let (x, y, _, _) = tile_position(monaco, 12);
        assert_eq!((x, y), (2132, 1493));
        let slope = |p: LonLat| (p.lat - 43.70) * 10_000.0;
        let png = tile(12, x, y, slope);
        let t = TerrainTile::decode(12, x, y, &png, TerrainEncoding::Terrarium).unwrap();
        let mut set = TerrainTiles::new(12);
        assert!(set.insert(t));
        let h = set.elevation(monaco).unwrap();
        assert!((f64::from(h) - slope(monaco)).abs() < 3.0, "{h}");
        assert_eq!(set.elevation(LonLat::new(8.0, 44.0)), None);
        let needed = TerrainTiles::tiles_for(&[monaco, LonLat::new(7.50, 43.78)], 12);
        assert!(needed.contains(&(12, x, y)) && needed.len() >= 2);
    }
}
