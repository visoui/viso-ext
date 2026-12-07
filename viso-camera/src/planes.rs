//! A 4:2:0 picture's planes as a camera lays them, gathered into NV12 and
//! turned upright.

/// A plane as it lies in memory: its samples from the top left,
/// `row_stride` bytes between rows and `pixel_stride` between samples.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Plane<'a> {
    pub(crate) data: &'a [u8],
    pub(crate) row_stride: usize,
    pub(crate) pixel_stride: usize,
}

impl Plane<'_> {
    /// Whether it holds `width` × `height` samples.
    fn covers(&self, width: usize, height: usize) -> bool {
        let last = height
            .saturating_sub(1)
            .checked_mul(self.row_stride)
            .zip(width.saturating_sub(1).checked_mul(self.pixel_stride))
            .and_then(|(rows, samples)| rows.checked_add(samples));
        width > 0 && height > 0 && last.is_some_and(|last| last < self.data.len())
    }

    fn at(&self, x: usize, y: usize) -> u8 {
        self.data[y * self.row_stride + x * self.pixel_stride]
    }
}

/// Where the sample shown at (`x`, `y`) of a `width` × `height` grid turned
/// `turns` quarter turns clockwise lies in the grid as it lies.
fn source(x: usize, y: usize, width: usize, height: usize, turns: u8) -> (usize, usize) {
    match turns % 4 {
        0 => (x, y),
        1 => (y, height - 1 - x),
        2 => (width - 1 - x, height - 1 - y),
        _ => (width - 1 - y, x),
    }
}

/// Gathers the `width` × `height` picture of `y`, `cb` and `cr` (chroma at
/// half the resolution both ways) into tightly packed NV12 planes in `luma`
/// and `chroma`, turned `turns` quarter turns clockwise; its size as it
/// shows. `None`, writing nothing, where a plane is too short.
pub(crate) fn gather_nv12(
    [y, cb, cr]: [Plane<'_>; 3],
    (width, height): (usize, usize),
    turns: u8,
    luma: &mut Vec<u8>,
    chroma: &mut Vec<u8>,
) -> Option<(usize, usize)> {
    let (half_width, half_height) = (width.div_ceil(2), height.div_ceil(2));
    if !y.covers(width, height)
        || !cb.covers(half_width, half_height)
        || !cr.covers(half_width, half_height)
    {
        return None;
    }
    let turned = |(w, h)| if turns % 2 == 1 { (h, w) } else { (w, h) };
    let (shown_width, shown_height) = turned((width, height));
    luma.clear();
    luma.reserve(shown_width * shown_height);
    if turns.is_multiple_of(4) && y.pixel_stride == 1 {
        for row in 0..height {
            let start = row * y.row_stride;
            luma.extend_from_slice(&y.data[start..start + width]);
        }
    } else {
        for oy in 0..shown_height {
            luma.extend((0..shown_width).map(|ox| {
                let (sx, sy) = source(ox, oy, width, height, turns);
                y.at(sx, sy)
            }));
        }
    }
    let (pairs_wide, pairs_high) = turned((half_width, half_height));
    chroma.clear();
    chroma.reserve(pairs_wide * pairs_high * 2);
    for oy in 0..pairs_high {
        for ox in 0..pairs_wide {
            let (sx, sy) = source(ox, oy, half_width, half_height, turns);
            chroma.extend_from_slice(&[cb.at(sx, sy), cr.at(sx, sy)]);
        }
    }
    Some((shown_width, shown_height))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 4 × 2 picture whose luma counts up row by row, its chroma pairs
    /// `10 + i` and `20 + i`, laid out as `layout` says.
    fn planes(layout: &str) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
        let y: Vec<u8> = (0..8).collect();
        match layout {
            // Cb and Cr interleaved, each its own plane over the other's
            // bytes: NV12 as Android lays it.
            "nv12" => (y, vec![10, 20, 11, 21], Vec::new()),
            "nv21" => (y, vec![20, 10, 21, 11], Vec::new()),
            _ => (y, vec![10, 11], vec![20, 21]),
        }
    }

    fn gather(layout: &str, turns: u8) -> ((usize, usize), Vec<u8>, Vec<u8>) {
        let (y, first, second) = planes(layout);
        let plane = |data, pixel_stride| Plane {
            data,
            row_stride: 4,
            pixel_stride,
        };
        let three = match layout {
            "nv12" => [plane(&y, 1), plane(&first, 2), plane(&first[1..], 2)],
            "nv21" => [plane(&y, 1), plane(&first[1..], 2), plane(&first, 2)],
            _ => [
                plane(&y, 1),
                Plane {
                    data: &first,
                    row_stride: 2,
                    pixel_stride: 1,
                },
                Plane {
                    data: &second,
                    row_stride: 2,
                    pixel_stride: 1,
                },
            ],
        };
        let (mut luma, mut chroma) = (Vec::new(), Vec::new());
        let size = gather_nv12(three, (4, 2), turns, &mut luma, &mut chroma).unwrap();
        (size, luma, chroma)
    }

    #[test]
    fn planes_of_any_layout_gather_into_nv12() {
        for layout in ["nv12", "nv21", "i420"] {
            let (size, luma, chroma) = gather(layout, 0);
            assert_eq!(size, (4, 2), "{layout}");
            assert_eq!(luma, (0..8).collect::<Vec<u8>>(), "{layout}");
            assert_eq!(chroma, [10, 20, 11, 21], "{layout}");
        }
    }

    /// Turned clockwise, the left column comes to the top, read from the
    /// bottom up.
    #[test]
    fn planes_turn_clockwise() {
        // 0 1 2 3
        // 4 5 6 7
        let (size, luma, chroma) = gather("i420", 1);
        assert_eq!(size, (2, 4));
        assert_eq!(luma, [4, 0, 5, 1, 6, 2, 7, 3]);
        assert_eq!(chroma, [10, 20, 11, 21]);
        let (size, luma, chroma) = gather("nv21", 2);
        assert_eq!(size, (4, 2));
        assert_eq!(luma, [7, 6, 5, 4, 3, 2, 1, 0]);
        assert_eq!(chroma, [11, 21, 10, 20]);
        let (size, luma, _) = gather("nv12", 3);
        assert_eq!(size, (2, 4));
        assert_eq!(luma, [3, 7, 2, 6, 1, 5, 0, 4]);
    }

    #[test]
    fn a_short_plane_gathers_nothing() {
        let y = [0u8; 7];
        let uv = [0u8; 4];
        let plane = |data, pixel_stride| Plane {
            data,
            row_stride: 4,
            pixel_stride,
        };
        let (mut luma, mut chroma) = (vec![1], vec![1]);
        let three = [plane(&y[..], 1), plane(&uv[..], 2), plane(&uv[1..], 2)];
        assert_eq!(gather_nv12(three, (4, 2), 0, &mut luma, &mut chroma), None);
        assert_eq!((luma, chroma), (vec![1], vec![1]));
    }
}
