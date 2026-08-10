//! Positions on the globe and the few measures navigation needs: great
//! circle distances and bearings, and projections onto polylines in a
//! local flat frame, which is exact enough over the length of a street.

/// Mean Earth radius, in metres.
pub const EARTH_RADIUS: f64 = 6_371_008.8;

/// Metres per degree of latitude.
pub const METRES_PER_DEGREE: f64 = EARTH_RADIUS * std::f64::consts::PI / 180.0;

/// A position, in degrees: longitude east, latitude north (WGS 84).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LonLat {
    pub lon: f64,
    pub lat: f64,
}

impl LonLat {
    pub const fn new(lon: f64, lat: f64) -> LonLat {
        LonLat { lon, lat }
    }

    /// The great circle distance to `other`, in metres.
    pub fn distance(self, other: LonLat) -> f64 {
        let (p1, p2) = (self.lat.to_radians(), other.lat.to_radians());
        let dp = p2 - p1;
        let dl = (other.lon - self.lon).to_radians();
        let a = (dp / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
        2.0 * EARTH_RADIUS * a.sqrt().min(1.0).asin()
    }

    /// The initial bearing towards `other`, in degrees clockwise from north,
    /// 0 up to 360.
    pub fn bearing(self, other: LonLat) -> f64 {
        let (p1, p2) = (self.lat.to_radians(), other.lat.to_radians());
        let dl = (other.lon - self.lon).to_radians();
        let y = dl.sin() * p2.cos();
        let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
        (y.atan2(x).to_degrees() + 360.0) % 360.0
    }

    /// The point `fraction` of the way to `other`, along a straight line in
    /// degrees: exact enough between two vertices of a street.
    pub fn lerp(self, other: LonLat, fraction: f64) -> LonLat {
        LonLat {
            lon: self.lon + (other.lon - self.lon) * fraction,
            lat: self.lat + (other.lat - self.lat) * fraction,
        }
    }

    /// The position `distance` metres away along `bearing` degrees.
    pub fn offset(self, bearing: f64, distance: f64) -> LonLat {
        let d = distance / EARTH_RADIUS;
        let b = bearing.to_radians();
        let p1 = self.lat.to_radians();
        let p2 = (p1.sin() * d.cos() + p1.cos() * d.sin() * b.cos()).asin();
        let l2 = self.lon.to_radians()
            + (b.sin() * d.sin() * p1.cos()).atan2(d.cos() - p1.sin() * p2.sin());
        LonLat {
            lon: (l2.to_degrees() + 540.0) % 360.0 - 180.0,
            lat: p2.to_degrees(),
        }
    }

    /// As fixed-point degrees times 10⁷, about a centimetre apart.
    pub fn to_e7(self) -> (i32, i32) {
        (to_e7(self.lon), to_e7(self.lat))
    }

    pub fn from_e7(lon: i32, lat: i32) -> LonLat {
        LonLat {
            lon: f64::from(lon) * 1e-7,
            lat: f64::from(lat) * 1e-7,
        }
    }
}

pub(crate) fn to_e7(degrees: f64) -> i32 {
    (degrees * 1e7)
        .round()
        .clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

/// The signed difference from bearing `from` to bearing `to`, in degrees,
/// -180 up to 180; positive turns right.
pub fn turn_angle(from: f64, to: f64) -> f64 {
    let d = (to - from).rem_euclid(360.0);
    if d > 180.0 { d - 360.0 } else { d }
}

/// A flat frame around a point: metres east and north, with the scale of
/// a degree of longitude taken at the frame's latitude.
#[derive(Clone, Copy, Debug)]
pub struct Frame {
    origin: LonLat,
    kx: f64,
}

impl Frame {
    pub fn new(origin: LonLat) -> Frame {
        Frame {
            origin,
            kx: METRES_PER_DEGREE * origin.lat.to_radians().cos(),
        }
    }

    /// `p` as metres east and north of the origin.
    #[inline]
    pub fn project(&self, p: LonLat) -> (f64, f64) {
        (
            (p.lon - self.origin.lon) * self.kx,
            (p.lat - self.origin.lat) * METRES_PER_DEGREE,
        )
    }

    pub fn unproject(&self, (x, y): (f64, f64)) -> LonLat {
        LonLat {
            lon: self.origin.lon + x / self.kx,
            lat: self.origin.lat + y / METRES_PER_DEGREE,
        }
    }
}

/// Where a point falls on a segment `a`–`b`, in a flat frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegmentHit {
    /// How far along the segment, 0 at `a`, 1 at `b`.
    pub t: f64,
    /// The distance from the point, in metres.
    pub distance: f64,
}

/// The point of segment `a`–`b` nearest to `p`, all in metres of one frame.
#[inline]
pub fn project_on_segment(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> SegmentHit {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let len2 = dx * dx + dy * dy;
    let t = if len2 > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / len2).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (a.0 + dx * t, a.1 + dy * t);
    SegmentHit {
        t,
        distance: ((p.0 - x).powi(2) + (p.1 - y).powi(2)).sqrt(),
    }
}

/// The length of a polyline, in metres.
pub fn polyline_length(points: &[LonLat]) -> f64 {
    points.windows(2).map(|w| w[0].distance(w[1])).sum()
}

/// A box of positions.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BBox {
    pub west: f64,
    pub south: f64,
    pub east: f64,
    pub north: f64,
}

impl BBox {
    pub const EMPTY: BBox = BBox {
        west: f64::INFINITY,
        south: f64::INFINITY,
        east: f64::NEG_INFINITY,
        north: f64::NEG_INFINITY,
    };

    pub fn extend(&mut self, p: LonLat) {
        self.west = self.west.min(p.lon);
        self.south = self.south.min(p.lat);
        self.east = self.east.max(p.lon);
        self.north = self.north.max(p.lat);
    }

    pub fn is_empty(&self) -> bool {
        self.west > self.east
    }

    pub fn contains(&self, p: LonLat) -> bool {
        p.lon >= self.west && p.lon <= self.east && p.lat >= self.south && p.lat <= self.north
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distances_and_bearings() {
        let monaco = LonLat::new(7.4246, 43.7384);
        let nice = LonLat::new(7.2620, 43.7102);
        let d = monaco.distance(nice);
        assert!((d - 13_400.0).abs() < 200.0, "{d}");
        let b = monaco.bearing(nice);
        assert!((b - 257.0).abs() < 2.0, "{b}");
        let there = monaco.offset(b, d);
        assert!(there.distance(nice) < 1.0);
        assert_eq!(turn_angle(350.0, 10.0), 20.0);
        assert_eq!(turn_angle(10.0, 350.0), -20.0);
        let (lon, lat) = monaco.to_e7();
        assert!(LonLat::from_e7(lon, lat).distance(monaco) < 0.02);
    }

    #[test]
    fn segments_project() {
        let hit = project_on_segment((5.0, 3.0), (0.0, 0.0), (10.0, 0.0));
        assert_eq!(hit.t, 0.5);
        assert_eq!(hit.distance, 3.0);
        let before = project_on_segment((-4.0, 3.0), (0.0, 0.0), (10.0, 0.0));
        assert_eq!(before.t, 0.0);
        assert_eq!(before.distance, 5.0);
        let frame = Frame::new(LonLat::new(7.42, 43.73));
        let p = LonLat::new(7.43, 43.74);
        let back = frame.unproject(frame.project(p));
        assert!(back.distance(p) < 1e-6);
        let (x, y) = frame.project(p);
        let flat = (x * x + y * y).sqrt();
        assert!((flat - LonLat::new(7.42, 43.73).distance(p)).abs() < 1.0);
    }
}
