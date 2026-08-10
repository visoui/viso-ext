//! Draws vector tiles from an archive into a PNG, to look at a build:
//! `cargo run --example render -- monaco.pmtiles 14 8529 5974 2 2 out.png`
//! draws the 2×2 tiles from 14/8529/5974, 256 pixels each.

use viso_map_build::mvt::{self, EXTENT, Shape};
use viso_tiles::Pmtiles;

const SIZE: usize = 256;

struct Canvas {
    width: usize,
    height: usize,
    rgb: Vec<u8>,
}

impl Canvas {
    fn blend(&mut self, x: i64, y: i64, color: [u8; 3]) {
        if x < 0 || y < 0 || x as usize >= self.width || y as usize >= self.height {
            return;
        }
        let i = (y as usize * self.width + x as usize) * 3;
        self.rgb[i..i + 3].copy_from_slice(&color);
    }

    /// Fills rings, even-odd, by scanlines.
    fn fill(&mut self, rings: &[Vec<[f64; 2]>], color: [u8; 3]) {
        let (mut y0, mut y1) = (f64::INFINITY, f64::NEG_INFINITY);
        for p in rings.iter().flatten() {
            y0 = y0.min(p[1]);
            y1 = y1.max(p[1]);
        }
        let (y0, y1) = (y0.max(0.0) as i64, y1.min(self.height as f64 - 1.0) as i64);
        let mut xs = Vec::new();
        for y in y0..=y1 {
            let fy = y as f64 + 0.5;
            xs.clear();
            for ring in rings {
                for i in 0..ring.len() {
                    let (a, b) = (ring[i], ring[(i + 1) % ring.len()]);
                    if (a[1] > fy) != (b[1] > fy) {
                        xs.push(a[0] + (fy - a[1]) / (b[1] - a[1]) * (b[0] - a[0]));
                    }
                }
            }
            xs.sort_by(f64::total_cmp);
            for pair in xs.as_chunks::<2>().0 {
                for x in pair[0].round() as i64..pair[1].round() as i64 {
                    self.blend(x, y, color);
                }
            }
        }
    }

    fn line(&mut self, a: [f64; 2], b: [f64; 2], color: [u8; 3]) {
        let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().max(1.0) as i64;
        for s in 0..=steps {
            let t = s as f64 / steps as f64;
            self.blend(
                (a[0] + (b[0] - a[0]) * t) as i64,
                (a[1] + (b[1] - a[1]) * t) as i64,
                color,
            );
        }
    }

    fn png(&self) -> Vec<u8> {
        let mut raw = Vec::with_capacity((self.width * 3 + 1) * self.height);
        for row in self.rgb.chunks_exact(self.width * 3) {
            raw.push(0);
            raw.extend_from_slice(row);
        }
        let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut chunk = |kind: &[u8], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend_from_slice(data);
            out.extend_from_slice(&body);
            out.extend_from_slice(&viso_tiles::codec::crc32(&body).to_be_bytes());
        };
        let mut ihdr = Vec::new();
        ihdr.extend_from_slice(&(self.width as u32).to_be_bytes());
        ihdr.extend_from_slice(&(self.height as u32).to_be_bytes());
        ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
        chunk(b"IHDR", &ihdr);
        chunk(b"IDAT", &viso_tiles::codec::zlib(&raw, 6));
        chunk(b"IEND", &[]);
        out
    }
}

fn color(layer: &str) -> Option<[u8; 3]> {
    Some(match layer {
        "ocean" | "water_polygons" => [150, 190, 230],
        "water_lines" => [110, 160, 220],
        "land" => [200, 225, 185],
        "sites" => [230, 220, 200],
        "buildings" => [190, 180, 170],
        "pier_polygons" | "street_polygons" => [240, 240, 240],
        "streets" | "bridges" => [255, 255, 255],
        "boundaries" => [180, 80, 160],
        "ferries" => [60, 100, 200],
        _ => return None,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [file, z, x, y, cols, rows, out] = &args[..] else {
        eprintln!("usage: render <archive.pmtiles> <z> <x> <y> <cols> <rows> <out.png>");
        std::process::exit(2);
    };
    let (z, x, y): (u8, u32, u32) = (z.parse().unwrap(), x.parse().unwrap(), y.parse().unwrap());
    let (cols, rows): (usize, usize) = (cols.parse().unwrap(), rows.parse().unwrap());
    let archive = Pmtiles::open_blocking(file).expect("archive");
    let mut canvas = Canvas {
        width: cols * SIZE,
        height: rows * SIZE,
        rgb: vec![245; cols * rows * SIZE * SIZE * 3],
    };
    let scale = SIZE as f64 / f64::from(EXTENT);
    for r in 0..rows {
        for c in 0..cols {
            let Some(data) = archive
                .tile_blocking(z, x + c as u32, y + r as u32)
                .expect("tile")
            else {
                continue;
            };
            let (ox, oy) = ((c * SIZE) as f64, (r * SIZE) as f64);
            let at = |p: &[i32; 2]| [ox + f64::from(p[0]) * scale, oy + f64::from(p[1]) * scale];
            for layer in mvt::decode(&data).expect("mvt") {
                let Some(col) = color(&layer.name) else {
                    continue;
                };
                for f in &layer.features {
                    match &f.shape {
                        Shape::Polygons(rings) => {
                            let rings: Vec<Vec<[f64; 2]>> =
                                rings.iter().map(|r| r.iter().map(at).collect()).collect();
                            canvas.fill(&rings, col);
                        }
                        Shape::Lines(lines) => {
                            for l in lines {
                                for w in l.windows(2) {
                                    canvas.line(at(&w[0]), at(&w[1]), col);
                                }
                            }
                        }
                        Shape::Points(_) => {}
                    }
                }
            }
        }
    }
    std::fs::write(out, canvas.png()).expect("write");
}
