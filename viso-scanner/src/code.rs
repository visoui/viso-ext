//! What a read finds: codes, their formats, and where they lie in the
//! picture.

/// A code read in a picture.
#[derive(Debug, Clone, PartialEq)]
pub struct Code {
    pub format: Format,
    /// What it holds, as text: a URL, a product number, a ticket's data.
    pub text: String,
    /// Its corners in the picture, in texels from the picture's top left,
    /// clockwise as the picture shows them: from the code's own top left
    /// where its format marks one (a QR code's finder patterns), else from
    /// where it starts (a barcode's first bar, at the top).
    pub corners: [Point; 4],
}

impl Code {
    /// The middle of its corners.
    pub fn center(&self) -> Point {
        let (x, y) = self
            .corners
            .iter()
            .fold((0.0, 0.0), |(x, y), p| (x + p.x, y + p.y));
        Point::new(x / 4.0, y / 4.0)
    }
}

/// A place in a picture, in texels from its top left.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    pub fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// The kinds of code a read finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Aztec,
    Codabar,
    Code39,
    Code93,
    Code128,
    /// GS1 DataBar (RSS-14), and its limited form where the platform reads
    /// it.
    DataBar,
    DataBarExpanded,
    DataMatrix,
    Ean8,
    /// EAN-13. A UPC-A comes as [`Format::UpcA`], its twelve digits.
    Ean13,
    /// Interleaved 2 of 5, ITF-14 among them.
    Itf,
    MicroQr,
    /// PDF417, and its micro form where the platform reads it.
    Pdf417,
    Qr,
    UpcA,
    UpcE,
}

impl Format {
    /// Every format, in name order.
    pub const ALL: [Format; 16] = [
        Format::Aztec,
        Format::Codabar,
        Format::Code39,
        Format::Code93,
        Format::Code128,
        Format::DataBar,
        Format::DataBarExpanded,
        Format::DataMatrix,
        Format::Ean8,
        Format::Ean13,
        Format::Itf,
        Format::MicroQr,
        Format::Pdf417,
        Format::Qr,
        Format::UpcA,
        Format::UpcE,
    ];

    /// Its name, as `.vs` reads it: `qr`, `ean_13`, `code_128`…
    pub fn as_str(self) -> &'static str {
        match self {
            Format::Aztec => "aztec",
            Format::Codabar => "codabar",
            Format::Code39 => "code_39",
            Format::Code93 => "code_93",
            Format::Code128 => "code_128",
            Format::DataBar => "databar",
            Format::DataBarExpanded => "databar_expanded",
            Format::DataMatrix => "data_matrix",
            Format::Ean8 => "ean_8",
            Format::Ean13 => "ean_13",
            Format::Itf => "itf",
            Format::MicroQr => "micro_qr",
            Format::Pdf417 => "pdf417",
            Format::Qr => "qr",
            Format::UpcA => "upc_a",
            Format::UpcE => "upc_e",
        }
    }

    /// The format named `name`, as [`as_str`](Self::as_str) names it.
    pub fn from_name(name: &str) -> Option<Format> {
        Format::ALL.into_iter().find(|f| f.as_str() == name)
    }

    /// Whether it is a row of bars read across, not a two-dimensional
    /// symbol.
    pub fn is_linear(self) -> bool {
        !matches!(
            self,
            Format::Aztec | Format::DataMatrix | Format::MicroQr | Format::Pdf417 | Format::Qr
        )
    }
}

/// Whether `formats` asks for `format`: an empty list asks for every one.
pub(crate) fn wants(formats: &[Format], format: Format) -> bool {
    formats.is_empty() || formats.contains(&format)
}

/// The corners `points` outline, clockwise as the picture shows them, from
/// the point nearest `first`: four of them as they are, more cut to the four
/// that keep the most of their outline. `None` for fewer than three, or
/// points on a line.
pub(crate) fn quad(points: &[Point], first: Point) -> Option<[Point; 4]> {
    let mut hull = hull(points);
    if hull.len() < 3 {
        return None;
    }
    // A triangle's fourth corner, as a parallelogram's: across from the
    // corner facing its longest side, a code's square corner.
    if hull.len() == 3 {
        let corner = (0..3)
            .max_by(|&i, &j| {
                let side = |k: usize| distance(hull[(k + 1) % 3], hull[(k + 2) % 3]);
                side(i).total_cmp(&side(j))
            })
            .unwrap_or(0);
        let [a, b, c] = [hull[corner], hull[(corner + 1) % 3], hull[(corner + 2) % 3]];
        hull.push(Point::new(b.x + c.x - a.x, b.y + c.y - a.y));
        hull = self::hull(&hull);
        if hull.len() != 4 {
            return None;
        }
    }
    while hull.len() > 4 {
        // Drop the corner whose triangle with its neighbors is smallest.
        let n = hull.len();
        let at = (0..n)
            .min_by(|&i, &j| {
                let area =
                    |k: usize| triangle(hull[(k + n - 1) % n], hull[k], hull[(k + 1) % n]).abs();
                area(i).total_cmp(&area(j))
            })
            .unwrap_or(0);
        hull.remove(at);
    }
    let start = (0..4)
        .min_by(|&i, &j| distance(hull[i], first).total_cmp(&distance(hull[j], first)))
        .unwrap_or(0);
    Some(std::array::from_fn(|k| hull[(start + k) % 4]))
}

/// The convex hull of `points`, clockwise as the picture shows them (its y
/// grows down), with no point on a straight run.
fn hull(points: &[Point]) -> Vec<Point> {
    let mut sorted: Vec<Point> = points
        .iter()
        .copied()
        .filter(|p| p.x.is_finite() && p.y.is_finite())
        .collect();
    sorted.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    sorted.dedup();
    if sorted.len() < 3 {
        return sorted;
    }
    // Andrew's monotone chain: each half keeps turning one way.
    let mut out: Vec<Point> = Vec::with_capacity(sorted.len() * 2);
    for pass in 0..2 {
        let start = out.len();
        let mut order: Vec<Point> = sorted.clone();
        if pass == 1 {
            order.reverse();
        }
        for p in order {
            while out.len() >= start + 2
                && triangle(out[out.len() - 2], out[out.len() - 1], p) <= 1e-3
            {
                out.pop();
            }
            out.push(p);
        }
        out.pop();
    }
    out
}

/// Twice the signed area of `a b c`: positive when it turns clockwise as the
/// picture shows it.
fn triangle(a: Point, b: Point, c: Point) -> f32 {
    (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
}

fn distance(a: Point, b: Point) -> f32 {
    (a.x - b.x).hypot(a.y - b.y)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(x: f32, y: f32) -> Point {
        Point::new(x, y)
    }

    #[test]
    fn every_format_goes_by_its_name() {
        for format in Format::ALL {
            assert_eq!(Format::from_name(format.as_str()), Some(format));
        }
        assert_eq!(Format::from_name("qr_code"), None);
        assert!(Format::Ean13.is_linear() && !Format::Qr.is_linear());
    }

    #[test]
    fn corners_go_clockwise_from_the_first() {
        // As a reader lists a QR code's: top left, top right, bottom left,
        // bottom right.
        let z = [p(0.0, 0.0), p(10.0, 0.0), p(0.0, 10.0), p(10.0, 10.0)];
        assert_eq!(
            quad(&z, z[0]),
            Some([p(0.0, 0.0), p(10.0, 0.0), p(10.0, 10.0), p(0.0, 10.0)])
        );
        assert_eq!(quad(&z, p(11.0, 11.0)).map(|q| q[0]), Some(p(10.0, 10.0)));
        // Points inside and along the outline are left out, and a fifth
        // corner nearly on a side cut.
        let many = [
            p(0.0, 0.0),
            p(5.0, 0.0),
            p(10.0, 0.0),
            p(10.0, 10.0),
            p(5.0, 5.0),
            p(0.0, 10.0),
            p(-0.2, 5.0),
        ];
        assert_eq!(
            quad(&many, p(0.0, 0.0)),
            Some([p(0.0, 0.0), p(10.0, 0.0), p(10.0, 10.0), p(0.0, 10.0)])
        );
        // Three make a parallelogram; two make nothing.
        assert_eq!(
            quad(&[p(0.0, 0.0), p(4.0, 0.0), p(0.0, 2.0)], p(0.0, 0.0)),
            Some([p(0.0, 0.0), p(4.0, 0.0), p(4.0, 2.0), p(0.0, 2.0)])
        );
        assert_eq!(quad(&[p(0.0, 0.0), p(4.0, 0.0)], p(0.0, 0.0)), None);
        assert_eq!(
            quad(&[p(0.0, 0.0), p(4.0, 0.0), p(8.0, 0.0)], p(0.0, 0.0)),
            None
        );
    }
}
