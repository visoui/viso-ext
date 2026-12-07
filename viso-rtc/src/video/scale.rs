//! Pictures brought to the size a track sends at, as tight NV12 planes
//! in studio-range BT.709: bilinear, in fixed point, from NV12 or BGRA.

use super::{Matrix, Pixels, VideoFrame};

/// Tight NV12 planes of a picture.
#[derive(Debug, Default, Clone)]
pub(crate) struct Planes {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) y: Vec<u8>,
    pub(crate) uv: Vec<u8>,
}

impl Planes {
    pub(crate) fn resize(&mut self, width: u32, height: u32) {
        self.width = width;
        self.height = height;
        let (w, h) = (width as usize, height as usize);
        self.y.resize(w * h, 0);
        self.uv.resize(w * h / 2, 0);
    }
}

/// A step across source samples for an output one: the source sample
/// before it, the one after, and the weight of the one after, in 1/256.
type Step = (usize, usize, u32);

/// The steps across `from` samples for `to`.
fn steps(from: usize, to: usize, out: &mut Vec<Step>) {
    out.clear();
    let scale = from as f64 / to as f64;
    let last = from.saturating_sub(1);
    for i in 0..to {
        let x = ((i as f64 + 0.5) * scale - 0.5).clamp(0.0, last as f64);
        let at = x as usize;
        let weight = ((x - at as f64) * 256.0).round() as u32;
        out.push((at, (at + 1).min(last), weight.min(256)));
    }
}

/// The steps for a source size and an output one.
#[derive(Default)]
struct Steps {
    key: (u32, u32, u32, u32),
    luma_x: Vec<Step>,
    luma_y: Vec<Step>,
    chroma_x: Vec<Step>,
    chroma_y: Vec<Step>,
}

/// What a scaler keeps between pictures: its steps for the last sizes,
/// and BGRA turned to NV12 at its own size before scaling.
#[derive(Default)]
pub(crate) struct Scaler {
    steps: Steps,
    converted: Planes,
}

/// A sample between `a` and `b`, `weight` of the way, in 1/256.
fn mix(a: u32, b: u32, weight: u32) -> u32 {
    (a * (256 - weight) + b * weight + 128) >> 8
}

impl Scaler {
    /// Writes `frame` into `out`, at `out`'s size.
    pub(crate) fn scale(&mut self, frame: &VideoFrame<'_>, out: &mut Planes) {
        let (width, height) = (frame.width, frame.height);
        let (y, y_stride, uv, uv_stride, colors) = match frame.pixels {
            Pixels::Nv12 {
                y,
                y_stride,
                uv,
                uv_stride,
                matrix,
                full_range,
            } => (y, y_stride, uv, uv_stride, to_bt709(matrix, full_range)),
            Pixels::Bgra { data, stride } => {
                bgra_to_nv12(data, stride, width, height, &mut self.converted);
                let planes = &self.converted;
                (
                    &planes.y[..],
                    width as usize,
                    &planes.uv[..],
                    width as usize,
                    None,
                )
            }
        };
        self.steps
            .resample(y, y_stride, uv, uv_stride, width, height, out);
        if let Some(colors) = colors {
            colors.apply(out);
        }
    }
}

impl Steps {
    /// Writes the planes of a `width × height` picture into `out`, at
    /// `out`'s size.
    #[allow(clippy::too_many_arguments)]
    fn resample(
        &mut self,
        y: &[u8],
        y_stride: usize,
        uv: &[u8],
        uv_stride: usize,
        width: u32,
        height: u32,
        out: &mut Planes,
    ) {
        let (w, h) = (width as usize, height as usize);
        let (ow, oh) = (out.width as usize, out.height as usize);
        if (out.width, out.height) == (width, height) {
            for row in 0..h {
                out.y[row * w..row * w + w].copy_from_slice(&y[row * y_stride..row * y_stride + w]);
            }
            for row in 0..h / 2 {
                out.uv[row * w..row * w + w]
                    .copy_from_slice(&uv[row * uv_stride..row * uv_stride + w]);
            }
            return;
        }
        let key = (width, height, out.width, out.height);
        if key != self.key {
            self.key = key;
            steps(w, ow, &mut self.luma_x);
            steps(h, oh, &mut self.luma_y);
            steps(w / 2, ow / 2, &mut self.chroma_x);
            steps(h / 2, oh / 2, &mut self.chroma_y);
        }
        for (row, &(sy, ny, wy)) in self.luma_y.iter().enumerate() {
            let (top, bottom) = (&y[sy * y_stride..], &y[ny * y_stride..]);
            let line = &mut out.y[row * ow..row * ow + ow];
            for (out, &(sx, nx, wx)) in line.iter_mut().zip(&self.luma_x) {
                let a = mix(u32::from(top[sx]), u32::from(top[nx]), wx);
                let b = mix(u32::from(bottom[sx]), u32::from(bottom[nx]), wx);
                *out = mix(a, b, wy) as u8;
            }
        }
        for (row, &(sy, ny, wy)) in self.chroma_y.iter().enumerate() {
            let (top, bottom) = (&uv[sy * uv_stride..], &uv[ny * uv_stride..]);
            let line = &mut out.uv[row * ow..row * ow + ow];
            for (pair, &(sx, nx, wx)) in line.as_chunks_mut::<2>().0.iter_mut().zip(&self.chroma_x)
            {
                for (c, out) in pair.iter_mut().enumerate() {
                    let (s, n) = (sx * 2 + c, nx * 2 + c);
                    let a = mix(u32::from(top[s]), u32::from(top[n]), wx);
                    let b = mix(u32::from(bottom[s]), u32::from(bottom[n]), wx);
                    *out = mix(a, b, wy) as u8;
                }
            }
        }
    }
}

/// Rows turning a picture's samples, less their zeros, into studio-range
/// BT.709 ones, in 1/65536ths: luma from all three, chroma from chroma.
struct Colors {
    black: i32,
    rows: [[i32; 3]; 3],
}

/// The luma weights of red and blue in `matrix`.
fn weights(matrix: Matrix) -> (f64, f64) {
    match matrix {
        Matrix::Bt601 => (0.299, 0.114),
        Matrix::Bt709 => (0.2126, 0.0722),
        Matrix::Bt2020 => (0.2627, 0.0593),
    }
}

/// What turns samples of `matrix` and range into studio-range BT.709;
/// `None` where they are so.
fn to_bt709(matrix: Matrix, full_range: bool) -> Option<Colors> {
    if matrix == Matrix::Bt709 && !full_range {
        return None;
    }
    // Y′, Pb and Pr from the samples, then R′G′B′ from those.
    let (luma, chroma) = if full_range {
        (255.0, 255.0)
    } else {
        (219.0, 224.0)
    };
    let (kr, kb) = weights(matrix);
    let kg = 1.0 - kr - kb;
    let rgb = [
        [1.0 / luma, 0.0, 2.0 * (1.0 - kr) / chroma],
        [
            1.0 / luma,
            -2.0 * (1.0 - kb) * kb / kg / chroma,
            -2.0 * (1.0 - kr) * kr / kg / chroma,
        ],
        [1.0 / luma, 2.0 * (1.0 - kb) / chroma, 0.0],
    ];
    // R′G′B′ to studio-range BT.709 samples.
    let (kr, kb) = weights(Matrix::Bt709);
    let kg = 1.0 - kr - kb;
    let ycc = [
        [219.0 * kr, 219.0 * kg, 219.0 * kb],
        [
            -224.0 * kr / (2.0 * (1.0 - kb)),
            -224.0 * kg / (2.0 * (1.0 - kb)),
            112.0,
        ],
        [
            112.0,
            -224.0 * kg / (2.0 * (1.0 - kr)),
            -224.0 * kb / (2.0 * (1.0 - kr)),
        ],
    ];
    let mut rows = [[0; 3]; 3];
    for (i, row) in rows.iter_mut().enumerate() {
        for (j, out) in row.iter_mut().enumerate() {
            let value: f64 = (0..3).map(|k| ycc[i][k] * rgb[k][j]).sum();
            *out = (value * 65_536.0).round() as i32;
        }
    }
    Some(Colors {
        black: if full_range { 0 } else { 16 },
        rows,
    })
}

impl Colors {
    fn apply(&self, planes: &mut Planes) {
        let w = planes.width as usize;
        let m = &self.rows;
        let fixed = |v: i32| (v + 32_768) >> 16;
        for (row, line) in planes.y.chunks_exact_mut(w).enumerate() {
            let chroma = &planes.uv[row / 2 * w..row / 2 * w + w];
            for (luma, pair) in line
                .as_chunks_mut::<2>()
                .0
                .iter_mut()
                .zip(chroma.as_chunks::<2>().0)
            {
                let (cb, cr) = (i32::from(pair[0]) - 128, i32::from(pair[1]) - 128);
                let tint = m[0][1] * cb + m[0][2] * cr;
                for y in luma {
                    let v = fixed(m[0][0] * (i32::from(*y) - self.black) + tint) + 16;
                    *y = v.clamp(0, 255) as u8;
                }
            }
        }
        for pair in planes.uv.as_chunks_mut::<2>().0 {
            let (cb, cr) = (i32::from(pair[0]) - 128, i32::from(pair[1]) - 128);
            pair[0] = (fixed(m[1][1] * cb + m[1][2] * cr) + 128).clamp(0, 255) as u8;
            pair[1] = (fixed(m[2][1] * cb + m[2][2] * cr) + 128).clamp(0, 255) as u8;
        }
    }
}

/// BGRA rows as tight NV12 planes, studio-range BT.709.
fn bgra_to_nv12(data: &[u8], stride: usize, width: u32, height: u32, out: &mut Planes) {
    out.resize(width, height);
    let (w, h) = (width as usize, height as usize);
    // BT.709 in 8-bit studio range, in 1/65536ths.
    let luma = |r: i32, g: i32, b: i32| ((11_966 * r + 40_254 * g + 4_064 * b + 32_768) >> 16) + 16;
    for row in 0..h {
        let src = &data[row * stride..row * stride + w * 4];
        for (col, px) in src.as_chunks::<4>().0.iter().enumerate() {
            let (b, g, r) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            out.y[row * w + col] = luma(r, g, b).clamp(16, 235) as u8;
        }
    }
    for row in 0..h / 2 {
        for col in 0..w / 2 {
            let (mut r, mut g, mut b) = (0, 0, 0);
            for (dy, dx) in [(0, 0), (0, 1), (1, 0), (1, 1)] {
                let at = (row * 2 + dy) * stride + (col * 2 + dx) * 4;
                b += i32::from(data[at]);
                g += i32::from(data[at + 1]);
                r += i32::from(data[at + 2]);
            }
            let (r, g, b) = (r / 4, g / 4, b / 4);
            let cb = ((-6_596 * r - 22_189 * g + 28_784 * b + 32_768) >> 16) + 128;
            let cr = ((28_784 * r - 26_145 * g - 2_639 * b + 32_768) >> 16) + 128;
            out.uv[row * w + col * 2] = cb.clamp(16, 240) as u8;
            out.uv[row * w + col * 2 + 1] = cr.clamp(16, 240) as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
        let y = (0..w * h)
            .map(|i| ((i % w) * 255 / (w - 1)) as u8)
            .collect();
        let uv = (0..w * h / 2)
            .map(|i| if i % 2 == 0 { 64 } else { 192 })
            .collect();
        (y, uv)
    }

    #[test]
    fn a_picture_halves_smoothly() {
        let (y, uv) = gradient(64, 32);
        let mut out = Planes::default();
        out.resize(32, 16);
        let frame = VideoFrame {
            width: 64,
            height: 32,
            pixels: Pixels::Nv12 {
                y: &y,
                y_stride: 64,
                uv: &uv,
                uv_stride: 64,
                matrix: Matrix::Bt709,
                full_range: false,
            },
            time: Default::default(),
        };
        Scaler::default().scale(&frame, &mut out);
        for row in out.y.as_chunks::<32>().0 {
            assert!(row.windows(2).all(|p| p[1] >= p[0]), "{row:?}");
            assert!(row[0] < 8 && row[31] > 247, "{row:?}");
        }
        assert!(out.uv.as_chunks::<2>().0.iter().all(|p| *p == [64, 192]));
    }

    #[test]
    fn bgra_becomes_studio_range_planes() {
        let white = vec![255u8; 8 * 4 * 4];
        let mut out = Planes::default();
        out.resize(8, 4);
        let frame = VideoFrame {
            width: 8,
            height: 4,
            pixels: Pixels::Bgra {
                data: &white,
                stride: 32,
            },
            time: Default::default(),
        };
        Scaler::default().scale(&frame, &mut out);
        assert!(out.y.iter().all(|&v| v == 235));
        assert!(out.uv.iter().all(|&v| v == 128));
    }

    #[test]
    fn full_range_bt601_comes_out_studio_range_bt709() {
        // Full-range BT.601 for pure red, R′G′B′ (1, 0, 0).
        let (y601, cb601, cr601) = (76u8, 85u8, 255u8);
        let y = vec![y601; 4 * 2];
        let uv = [cb601, cr601].repeat(4);
        let frame = VideoFrame {
            width: 4,
            height: 2,
            pixels: Pixels::Nv12 {
                y: &y,
                y_stride: 4,
                uv: &uv,
                uv_stride: 4,
                matrix: Matrix::Bt601,
                full_range: true,
            },
            time: Default::default(),
        };
        let mut out = Planes::default();
        out.resize(4, 2);
        Scaler::default().scale(&frame, &mut out);
        // Studio-range BT.709 red: Y′ 63, Cb 102, Cr 240.
        let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
        assert!(out.y.iter().all(|&v| near(v, 63)), "{:?}", out.y);
        assert!(near(out.uv[0], 102) && near(out.uv[1], 240), "{:?}", out.uv);
    }
}
