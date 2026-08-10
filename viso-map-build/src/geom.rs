//! Geometry for tiling: web-mercator coordinates, simplification,
//! clipping to tiles, ring orientation, joining ways into rings, and
//! label points.

/// A point in the unit square of web mercator: x east, y south, 0 to 1.
pub type P = [f64; 2];

pub const MAX_LAT: f64 = 85.051_128_779_806_59;

/// `lon`, `lat` in degrees to the unit square.
#[inline]
pub fn mercator(lon: f64, lat: f64) -> P {
    let lat = lat.clamp(-MAX_LAT, MAX_LAT).to_radians();
    [
        (lon + 180.0) / 360.0,
        (1.0 - (lat.tan() + 1.0 / lat.cos()).ln() / std::f64::consts::PI) / 2.0,
    ]
}

/// A point of the unit square back to `lon`, `lat`.
pub fn unmercator(p: P) -> (f64, f64) {
    let lon = p[0] * 360.0 - 180.0;
    let lat = (std::f64::consts::PI * (1.0 - 2.0 * p[1]))
        .sinh()
        .atan()
        .to_degrees();
    (lon, lat)
}

/// Twice the signed area of a ring, in its units; positive when it turns
/// clockwise on screen (y down), as MVT wants outer rings.
pub fn ring_area2(ring: &[P]) -> f64 {
    let mut a = 0.0;
    for i in 0..ring.len() {
        let (p, q) = (ring[i], ring[(i + 1) % ring.len()]);
        a += p[0] * q[1] - q[0] * p[1];
    }
    a
}

/// A box: min x, min y, max x, max y.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rect {
    pub x0: f64,
    pub y0: f64,
    pub x1: f64,
    pub y1: f64,
}

impl Rect {
    pub const EMPTY: Rect = Rect {
        x0: f64::INFINITY,
        y0: f64::INFINITY,
        x1: f64::NEG_INFINITY,
        y1: f64::NEG_INFINITY,
    };

    pub fn of(points: &[P]) -> Rect {
        let mut r = Rect::EMPTY;
        for p in points {
            r.add(*p);
        }
        r
    }

    pub fn add(&mut self, p: P) {
        self.x0 = self.x0.min(p[0]);
        self.y0 = self.y0.min(p[1]);
        self.x1 = self.x1.max(p[0]);
        self.y1 = self.y1.max(p[1]);
    }

    pub fn union(&mut self, r: &Rect) {
        self.x0 = self.x0.min(r.x0);
        self.y0 = self.y0.min(r.y0);
        self.x1 = self.x1.max(r.x1);
        self.y1 = self.y1.max(r.y1);
    }

    pub fn is_empty(&self) -> bool {
        self.x0 > self.x1
    }

    pub fn intersects(&self, r: &Rect) -> bool {
        self.x0 <= r.x1 && r.x0 <= self.x1 && self.y0 <= r.y1 && r.y0 <= self.y1
    }

    pub fn width(&self) -> f64 {
        self.x1 - self.x0
    }

    pub fn height(&self) -> f64 {
        self.y1 - self.y0
    }
}

/// Douglas–Peucker: the points of `line` that keep it within `tolerance`.
pub fn simplify(line: &[P], tolerance: f64) -> Vec<P> {
    if line.len() <= 2 || tolerance <= 0.0 {
        return line.to_vec();
    }
    let mut keep = vec![false; line.len()];
    keep[0] = true;
    keep[line.len() - 1] = true;
    let t2 = tolerance * tolerance;
    let mut stack = vec![(0usize, line.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        if b <= a + 1 {
            continue;
        }
        let (mut best, mut best_d) = (0, -1.0);
        for i in a + 1..b {
            let d = segment_distance2(line[i], line[a], line[b]);
            if d > best_d {
                best_d = d;
                best = i;
            }
        }
        if best_d > t2 {
            keep[best] = true;
            stack.push((a, best));
            stack.push((best, b));
        }
    }
    line.iter()
        .zip(keep)
        .filter(|(_, k)| *k)
        .map(|(p, _)| *p)
        .collect()
}

/// Simplifies a closed ring (first point not repeated), keeping at least
/// a triangle, or nothing if it collapses.
pub fn simplify_ring(ring: &[P], tolerance: f64) -> Vec<P> {
    if ring.len() < 4 {
        return ring.to_vec();
    }
    // Split at the point farthest from the first, so both halves are
    // simplified with fixed ends.
    let far = (1..ring.len())
        .max_by(|&i, &j| dist2(ring[0], ring[i]).total_cmp(&dist2(ring[0], ring[j])))
        .unwrap_or(1);
    let mut first = simplify(&ring[..=far], tolerance);
    let mut second: Vec<P> = ring[far..].to_vec();
    second.push(ring[0]);
    let second = simplify(&second, tolerance);
    first.pop();
    first.extend_from_slice(&second[..second.len() - 1]);
    if first.len() < 3 { Vec::new() } else { first }
}

#[inline]
fn dist2(a: P, b: P) -> f64 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2)
}

#[inline]
fn segment_distance2(p: P, a: P, b: P) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len2 = dx * dx + dy * dy;
    if len2 == 0.0 {
        return dist2(p, a);
    }
    let t = (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / len2).clamp(0.0, 1.0);
    dist2(p, [a[0] + t * dx, a[1] + t * dy])
}

/// The pieces of `line` inside `r`.
pub fn clip_line(line: &[P], r: &Rect) -> Vec<Vec<P>> {
    let mut out: Vec<Vec<P>> = Vec::new();
    let mut current: Vec<P> = Vec::new();
    for w in line.windows(2) {
        match clip_segment(w[0], w[1], r) {
            Some((a, b, a_clipped, b_clipped)) => {
                if current.is_empty() || a_clipped {
                    if current.len() >= 2 {
                        out.push(std::mem::take(&mut current));
                    }
                    current.clear();
                    current.push(a);
                }
                current.push(b);
                if b_clipped {
                    out.push(std::mem::take(&mut current));
                }
            }
            None => {
                if current.len() >= 2 {
                    out.push(std::mem::take(&mut current));
                }
                current.clear();
            }
        }
    }
    if current.len() >= 2 {
        out.push(current);
    }
    out
}

/// Liang–Barsky: the part of `a`–`b` in `r`, and whether each end was cut.
fn clip_segment(a: P, b: P, r: &Rect) -> Option<(P, P, bool, bool)> {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [
        (-dx, a[0] - r.x0),
        (dx, r.x1 - a[0]),
        (-dy, a[1] - r.y0),
        (dy, r.y1 - a[1]),
    ] {
        if p == 0.0 {
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                if t > t1 {
                    return None;
                }
                t0 = t0.max(t);
            } else {
                if t < t0 {
                    return None;
                }
                t1 = t1.min(t);
            }
        }
    }
    Some((
        [a[0] + t0 * dx, a[1] + t0 * dy],
        [a[0] + t1 * dx, a[1] + t1 * dy],
        t0 > 0.0,
        t1 < 1.0,
    ))
}

/// Sutherland–Hodgman: a ring clipped to `r`; rings around a corner keep
/// the corner, and a ring outside comes back empty.
pub fn clip_ring(ring: &[P], r: &Rect) -> Vec<P> {
    let mut out = ring.to_vec();
    let edges: [(usize, f64, bool); 4] = [
        (0, r.x0, true),
        (0, r.x1, false),
        (1, r.y0, true),
        (1, r.y1, false),
    ];
    for (axis, v, keep_greater) in edges {
        if out.is_empty() {
            break;
        }
        let inside = |p: &P| {
            if keep_greater {
                p[axis] >= v
            } else {
                p[axis] <= v
            }
        };
        let input = std::mem::take(&mut out);
        let n = input.len();
        for i in 0..n {
            let (cur, prev) = (input[i], input[(i + n - 1) % n]);
            let (ci, pi) = (inside(&cur), inside(&prev));
            if ci {
                if !pi {
                    out.push(intersect(prev, cur, axis, v));
                }
                out.push(cur);
            } else if pi {
                out.push(intersect(prev, cur, axis, v));
            }
        }
    }
    out
}

fn intersect(a: P, b: P, axis: usize, v: f64) -> P {
    let t = (v - a[axis]) / (b[axis] - a[axis]);
    let mut p = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
    p[axis] = v;
    p
}

/// Whether `p` is inside `ring` (even-odd).
pub fn point_in_ring(p: P, ring: &[P]) -> bool {
    let mut inside = false;
    let n = ring.len();
    let mut j = n.wrapping_sub(1);
    for i in 0..n {
        let (a, b) = (ring[i], ring[j]);
        if (a[1] > p[1]) != (b[1] > p[1])
            && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
        {
            inside = !inside;
        }
        j = i;
    }
    inside
}

/// A point inside a polygon for its label: the centroid when inside,
/// else the middle of the widest inside run of a horizontal line through
/// it.
pub fn label_point(outer: &[P], holes: &[Vec<P>]) -> P {
    let inside = |p: P| point_in_ring(p, outer) && holes.iter().all(|h| !point_in_ring(p, h));
    let a = ring_area2(outer);
    let mut c = [0.0, 0.0];
    if a.abs() > 0.0 {
        for i in 0..outer.len() {
            let (p, q) = (outer[i], outer[(i + 1) % outer.len()]);
            let f = p[0] * q[1] - q[0] * p[1];
            c[0] += (p[0] + q[0]) * f;
            c[1] += (p[1] + q[1]) * f;
        }
        c = [c[0] / (3.0 * a), c[1] / (3.0 * a)];
        if inside(c) {
            return c;
        }
    }
    let r = Rect::of(outer);
    let mut best = (outer.first().copied().unwrap_or([0.0, 0.0]), -1.0);
    for k in 1..8 {
        let y = r.y0 + r.height() * k as f64 / 8.0;
        let mut xs: Vec<f64> = Vec::new();
        for ring in std::iter::once(outer).chain(holes.iter().map(|h| h.as_slice())) {
            for i in 0..ring.len() {
                let (p, q) = (ring[i], ring[(i + 1) % ring.len()]);
                if (p[1] > y) != (q[1] > y) {
                    xs.push(p[0] + (y - p[1]) / (q[1] - p[1]) * (q[0] - p[0]));
                }
            }
        }
        xs.sort_by(f64::total_cmp);
        for pair in xs.as_chunks::<2>().0 {
            let w = pair[1] - pair[0];
            if w > best.1 {
                best = ([(pair[0] + pair[1]) / 2.0, y], w);
            }
        }
    }
    best.0
}

/// A ring's area on the earth taken as a sphere, in m², positive when it
/// turns clockwise on screen like [`ring_area2`].
pub fn sphere_area(ring: &[P]) -> f64 {
    const R: f64 = 6_378_137.0;
    let mut sum = 0.0;
    for i in 0..ring.len() {
        let (a, b) = (unmercator(ring[i]), unmercator(ring[(i + 1) % ring.len()]));
        sum += (b.0 - a.0).to_radians() * (a.1.to_radians().sin() + b.1.to_radians().sin());
    }
    sum * R * R / 2.0
}

/// Joins ways (as id lists) end to end into closed rings; answers the
/// rings, each without its closing repeat, and how many ways were left
/// over unclosed.
pub fn join_rings(mut ways: Vec<Vec<i64>>) -> (Vec<Vec<i64>>, usize) {
    let mut rings = Vec::new();
    ways.retain(|w| w.len() >= 2);
    let mut open: Vec<Vec<i64>> = Vec::new();
    for w in ways {
        if w.first() == w.last() && w.len() >= 4 {
            let mut r = w;
            r.pop();
            rings.push(r);
        } else {
            open.push(w);
        }
    }
    // Repeatedly extend a chain by any way sharing an end.
    let mut left = 0;
    while let Some(mut chain) = open.pop() {
        loop {
            if chain.first() == chain.last() && chain.len() >= 4 {
                chain.pop();
                rings.push(chain);
                break;
            }
            let end = *chain.last().unwrap();
            let start = chain[0];
            let found = open.iter().position(|w| {
                w[0] == end
                    || *w.last().unwrap() == end
                    || w[0] == start
                    || *w.last().unwrap() == start
            });
            let Some(i) = found else {
                left += 1;
                break;
            };
            let mut w = open.swap_remove(i);
            if w[0] == end {
                chain.extend_from_slice(&w[1..]);
            } else if *w.last().unwrap() == end {
                w.reverse();
                chain.extend_from_slice(&w[1..]);
            } else if *w.last().unwrap() == start {
                w.pop();
                w.extend_from_slice(&chain);
                chain = w;
            } else {
                w.reverse();
                w.pop();
                w.extend_from_slice(&chain);
                chain = w;
            }
        }
    }
    (rings, left)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_round_trips() {
        let p = mercator(7.4246, 43.7384);
        let (lon, lat) = unmercator(p);
        assert!((lon - 7.4246).abs() < 1e-9 && (lat - 43.7384).abs() < 1e-9);
        assert_eq!(mercator(0.0, 0.0), [0.5, 0.5]);
    }

    #[test]
    fn lines_simplify_and_clip() {
        let line = [[0.0, 0.0], [1.0, 0.01], [2.0, 0.0], [3.0, 2.0]];
        assert_eq!(
            simplify(&line, 0.1),
            vec![[0.0, 0.0], [2.0, 0.0], [3.0, 2.0]]
        );
        let r = Rect {
            x0: 0.5,
            y0: -1.0,
            x1: 2.5,
            y1: 1.0,
        };
        let pieces = clip_line(&line, &r);
        assert_eq!(pieces.len(), 1);
        assert_eq!(pieces[0][0], [0.5, 0.005]);
        assert_eq!(*pieces[0].last().unwrap(), [2.5, 1.0]);
        // In, out, in again: two pieces.
        let zig = [[0.0, 0.0], [0.0, 5.0], [1.0, 5.0], [1.0, 0.0]];
        let r = Rect {
            x0: -1.0,
            y0: -1.0,
            x1: 2.0,
            y1: 2.0,
        };
        assert_eq!(clip_line(&zig, &r).len(), 2);
    }

    #[test]
    fn rings_clip_orient_and_join() {
        let square = [[0.0, 0.0], [4.0, 0.0], [4.0, 4.0], [0.0, 4.0]];
        assert!(ring_area2(&square) > 0.0);
        let r = Rect {
            x0: 2.0,
            y0: 2.0,
            x1: 10.0,
            y1: 10.0,
        };
        let clipped = clip_ring(&square, &r);
        assert!((ring_area2(&clipped) / 2.0 - 4.0).abs() < 1e-9);
        let away = Rect {
            x0: 20.0,
            y0: 20.0,
            x1: 30.0,
            y1: 30.0,
        };
        assert!(clip_ring(&square, &away).is_empty());
        assert!(point_in_ring([1.0, 1.0], &square));
        let c = label_point(&square, &[]);
        assert_eq!(c, [2.0, 2.0]);
        // A U shape, whose centroid is outside.
        let u = [
            [0.0, 0.0],
            [3.0, 0.0],
            [3.0, 3.0],
            [2.0, 3.0],
            [2.0, 1.0],
            [1.0, 1.0],
            [1.0, 3.0],
            [0.0, 3.0],
        ];
        assert!(point_in_ring(label_point(&u, &[]), &u));
        let (rings, left) = join_rings(vec![vec![1, 2, 3], vec![5, 4, 3], vec![5, 1], vec![7, 8]]);
        assert_eq!(left, 1);
        assert_eq!(rings.len(), 1);
        assert_eq!(rings[0].len(), 5);
    }
}
