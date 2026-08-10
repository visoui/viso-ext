//! Tile addresses: the PMTiles tile id (zoom bands, each walked along a
//! Hilbert curve), and the tiles a geographic box covers.

use crate::Bounds;

/// The deepest zoom a tile id can address.
pub const MAX_ZOOM: u8 = 31;

/// Tile ids before zoom `z`: 1 + 4 + … + 4^(z-1).
fn zoom_base(z: u8) -> u64 {
    ((1u128 << (2 * u32::from(z))) - 1) as u64 / 3
}

/// The PMTiles id of tile `z/x/y`: every tile of a lower zoom first, then
/// this zoom's tiles in Hilbert order, so nearby tiles have nearby ids.
/// `None` when `x` or `y` lies outside the zoom's grid.
pub fn tile_id(z: u8, x: u32, y: u32) -> Option<u64> {
    if z > MAX_ZOOM {
        return None;
    }
    let n = 1u64 << z;
    let (mut x, mut y) = (u64::from(x), u64::from(y));
    if x >= n || y >= n {
        return None;
    }
    let mut d = 0u64;
    let mut s = n >> 1;
    while s > 0 {
        let rx = u64::from(x & s != 0);
        let ry = u64::from(y & s != 0);
        d += s * s * ((3 * rx) ^ ry);
        rotate(s, &mut x, &mut y, rx, ry);
        s >>= 1;
    }
    Some(zoom_base(z) + d)
}

/// The tile `(z, x, y)` an id names.
pub fn tile_coord(id: u64) -> (u8, u32, u32) {
    let mut z = 0u8;
    while z < MAX_ZOOM && zoom_base(z + 1) <= id {
        z += 1;
    }
    let mut t = id - zoom_base(z);
    let n = 1u64 << z;
    let (mut x, mut y) = (0u64, 0u64);
    let mut s = 1u64;
    while s < n {
        let rx = 1 & (t / 2);
        let ry = 1 & (t ^ rx);
        rotate(s, &mut x, &mut y, rx, ry);
        x += s * rx;
        y += s * ry;
        t /= 4;
        s *= 2;
    }
    (z, x as u32, y as u32)
}

fn rotate(n: u64, x: &mut u64, y: &mut u64, rx: u64, ry: u64) {
    if ry == 0 {
        if rx == 1 {
            // Only the bits below `n` matter from here on.
            *x = (n - 1).wrapping_sub(*x);
            *y = (n - 1).wrapping_sub(*y);
        }
        std::mem::swap(x, y);
    }
}

/// The column of the tile holding longitude `lon` at zoom `z`.
pub fn lon_to_x(lon: f64, z: u8) -> u32 {
    let n = (1u64 << z) as f64;
    let x = ((lon + 180.0) / 360.0 * n).floor();
    x.clamp(0.0, n - 1.0) as u32
}

/// The row of the tile holding latitude `lat` at zoom `z`, rows growing
/// south as XYZ tiles do.
pub fn lat_to_y(lat: f64, z: u8) -> u32 {
    let n = (1u64 << z) as f64;
    let lat = lat.clamp(-85.051_128_78, 85.051_128_78).to_radians();
    let y = ((1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0 * n).floor();
    y.clamp(0.0, n - 1.0) as u32
}

/// The west, south, east and north edges of tile `z/x/y`, in degrees.
pub fn tile_bounds(z: u8, x: u32, y: u32) -> Bounds {
    let n = (1u64 << z) as f64;
    let lon = |x: f64| x / n * 360.0 - 180.0;
    let lat = |y: f64| {
        (std::f64::consts::PI * (1.0 - 2.0 * y / n))
            .sinh()
            .atan()
            .to_degrees()
    };
    Bounds {
        west: lon(f64::from(x)),
        south: lat(f64::from(y) + 1.0),
        east: lon(f64::from(x) + 1.0),
        north: lat(f64::from(y)),
    }
}

/// The tiles of one zoom inside a box: inclusive column and row ranges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TileRange {
    pub z: u8,
    pub min_x: u32,
    pub min_y: u32,
    pub max_x: u32,
    pub max_y: u32,
}

impl TileRange {
    /// The tiles at zoom `z` that `bounds` touches.
    pub fn covering(bounds: &Bounds, z: u8) -> TileRange {
        TileRange {
            z,
            min_x: lon_to_x(bounds.west, z),
            max_x: lon_to_x(bounds.east, z),
            min_y: lat_to_y(bounds.north, z),
            max_y: lat_to_y(bounds.south, z),
        }
    }

    pub fn count(&self) -> u64 {
        u64::from(self.max_x - self.min_x + 1) * u64::from(self.max_y - self.min_y + 1)
    }

    pub fn contains(&self, x: u32, y: u32) -> bool {
        (self.min_x..=self.max_x).contains(&x) && (self.min_y..=self.max_y).contains(&y)
    }

    /// Each `(x, y)` of the range, row by row.
    pub fn iter(&self) -> impl Iterator<Item = (u32, u32)> + use<> {
        let range = *self;
        (range.min_y..=range.max_y)
            .flat_map(move |y| (range.min_x..=range.max_x).map(move |x| (x, y)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_follow_the_pmtiles_curve() {
        assert_eq!(tile_id(0, 0, 0), Some(0));
        assert_eq!(tile_id(1, 0, 0), Some(1));
        assert_eq!(tile_id(1, 0, 1), Some(2));
        assert_eq!(tile_id(1, 1, 1), Some(3));
        assert_eq!(tile_id(1, 1, 0), Some(4));
        assert_eq!(tile_id(2, 0, 0), Some(5));
        assert_eq!(tile_id(3, 0, 0), Some(21));
        assert_eq!(tile_id(3, 7, 0), Some(84));
        assert_eq!(tile_id(1, 2, 0), None);
    }

    #[test]
    fn ids_round_trip_at_every_zoom() {
        for z in 0..=MAX_ZOOM {
            let n = 1u64 << z;
            for (x, y) in [
                (0, 0),
                (n - 1, 0),
                (0, n - 1),
                (n - 1, n - 1),
                (n / 3, n / 2),
            ] {
                let id = tile_id(z, x as u32, y as u32).unwrap();
                assert_eq!(tile_coord(id), (z, x as u32, y as u32), "z{z} {x}/{y}");
            }
        }
        for id in 0..10_000 {
            let (z, x, y) = tile_coord(id);
            assert_eq!(tile_id(z, x, y), Some(id));
        }
    }

    #[test]
    fn a_box_covers_its_tiles() {
        let monaco = Bounds {
            west: 7.409,
            south: 43.72,
            east: 7.44,
            north: 43.752,
        };
        let range = TileRange::covering(&monaco, 14);
        assert_eq!((range.min_x, range.min_y), (8529, 5973));
        assert!(range.count() >= 4);
        let tile = tile_bounds(14, range.min_x, range.min_y);
        assert!(tile.west <= monaco.west && tile.north >= monaco.north);
    }
}
