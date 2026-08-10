//! A PNG decoder for terrain tiles: every colour type and bit depth,
//! without interlacing, to 8-bit RGBA.

use super::ElevationError;

/// Pixels, 8-bit RGBA, rows from the top.
#[derive(Clone, Debug, PartialEq)]
pub struct Image {
    pub width: usize,
    pub height: usize,
    pub rgba: Vec<u8>,
}

impl Image {
    #[inline]
    pub fn pixel(&self, x: usize, y: usize) -> [u8; 4] {
        let i = (y * self.width + x) * 4;
        [
            self.rgba[i],
            self.rgba[i + 1],
            self.rgba[i + 2],
            self.rgba[i + 3],
        ]
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= u32::from(b);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
    }
    !c
}

/// Decodes a PNG file.
pub fn decode(bytes: &[u8]) -> Result<Image, ElevationError> {
    let bad = ElevationError::Format;
    if bytes.len() < 8 || bytes[..8] != [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a] {
        return Err(bad("not a PNG file"));
    }
    let mut at = 8;
    let mut header: Option<(usize, usize, u8, u8)> = None;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut transparent: Option<Vec<u8>> = None;
    let mut data = Vec::new();
    while at + 12 <= bytes.len() {
        let len = u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        let kind = &bytes[at + 4..at + 8];
        let body = bytes
            .get(at + 8..at + 8 + len)
            .ok_or(bad("PNG chunk runs past the end"))?;
        let crc = bytes
            .get(at + 8 + len..at + 12 + len)
            .ok_or(bad("PNG chunk runs past the end"))?;
        if crc32(&bytes[at + 4..at + 8 + len]) != u32::from_be_bytes(crc.try_into().unwrap()) {
            return Err(bad("PNG chunk fails its check"));
        }
        match kind {
            b"IHDR" => {
                if len != 13 {
                    return Err(bad("PNG header"));
                }
                let w = u32::from_be_bytes(body[0..4].try_into().unwrap()) as usize;
                let h = u32::from_be_bytes(body[4..8].try_into().unwrap()) as usize;
                let (depth, color, interlace) = (body[8], body[9], body[12]);
                if interlace != 0 {
                    return Err(ElevationError::Unsupported("interlaced PNG"));
                }
                if w == 0 || h == 0 || w > 1 << 14 || h > 1 << 14 {
                    return Err(bad("PNG size"));
                }
                let ok = match color {
                    0 => matches!(depth, 1 | 2 | 4 | 8 | 16),
                    3 => matches!(depth, 1 | 2 | 4 | 8),
                    2 | 4 | 6 => matches!(depth, 8 | 16),
                    _ => false,
                };
                if !ok {
                    return Err(bad("PNG colour type and depth"));
                }
                header = Some((w, h, depth, color));
            }
            b"PLTE" => {
                palette = body
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .map(|c| [c[0], c[1], c[2], 255])
                    .collect();
            }
            b"tRNS" => transparent = Some(body.to_vec()),
            b"IDAT" => data.extend_from_slice(body),
            b"IEND" => break,
            _ => {}
        }
        at += 12 + len;
    }
    let (width, height, depth, color) = header.ok_or(bad("PNG without a header"))?;
    if let Some(t) = &transparent
        && color == 3
    {
        for (entry, &alpha) in palette.iter_mut().zip(t) {
            entry[3] = alpha;
        }
    }
    let channels = match color {
        0 | 3 => 1,
        4 => 2,
        2 => 3,
        _ => 4,
    };
    let bits = channels * depth as usize;
    let stride = (width * bits).div_ceil(8);
    let step = bits.div_ceil(8).max(1);
    let raw = miniz_oxide::inflate::decompress_to_vec_zlib_with_limit(&data, (stride + 1) * height)
        .map_err(|_| bad("PNG data does not inflate"))?;
    if raw.len() < (stride + 1) * height {
        return Err(bad("PNG data is short"));
    }

    // Undo the row filters.
    let mut rows = vec![0u8; stride * height];
    for y in 0..height {
        let filter = raw[y * (stride + 1)];
        let src = &raw[y * (stride + 1) + 1..(y + 1) * (stride + 1)];
        let (done, rest) = rows.split_at_mut(y * stride);
        let prev = if y > 0 {
            &done[(y - 1) * stride..]
        } else {
            &[][..]
        };
        let cur = &mut rest[..stride];
        for i in 0..stride {
            let a = if i >= step { cur[i - step] } else { 0 };
            let b = if y > 0 { prev[i] } else { 0 };
            let c = if y > 0 && i >= step {
                prev[i - step]
            } else {
                0
            };
            cur[i] = src[i].wrapping_add(match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                4 => paeth(a, b, c),
                _ => return Err(bad("PNG row filter")),
            });
        }
    }

    let mut rgba = Vec::with_capacity(width * height * 4);
    let trns16 = |t: &[u8], k: usize| {
        t.get(k * 2..k * 2 + 2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]))
    };
    for y in 0..height {
        let row = &rows[y * stride..(y + 1) * stride];
        for x in 0..width {
            // A sample, scaled to 8 bits, and its raw value for tRNS.
            let sample = |k: usize| -> (u8, u16) {
                match depth {
                    16 => {
                        let i = (x * channels + k) * 2;
                        (row[i], u16::from_be_bytes([row[i], row[i + 1]]))
                    }
                    8 => (row[x * channels + k], u16::from(row[x * channels + k])),
                    d => {
                        let bit = x * d as usize;
                        let v = (row[bit / 8] >> (8 - d as usize - bit % 8)) & ((1u8 << d) - 1);
                        let scaled = if color == 3 {
                            v
                        } else {
                            (u16::from(v) * 255 / ((1u16 << d) - 1)) as u8
                        };
                        (scaled, u16::from(v))
                    }
                }
            };
            let px = match color {
                0 => {
                    let (g, raw) = sample(0);
                    let a = match &transparent {
                        Some(t) if trns16(t, 0) == Some(raw) => 0,
                        _ => 255,
                    };
                    [g, g, g, a]
                }
                2 => {
                    let (r, rr) = sample(0);
                    let (g, gg) = sample(1);
                    let (b, bb) = sample(2);
                    let a = match &transparent {
                        Some(t)
                            if trns16(t, 0) == Some(rr)
                                && trns16(t, 1) == Some(gg)
                                && trns16(t, 2) == Some(bb) =>
                        {
                            0
                        }
                        _ => 255,
                    };
                    [r, g, b, a]
                }
                3 => {
                    let (i, _) = sample(0);
                    *palette.get(i as usize).ok_or(bad("PNG palette index"))?
                }
                4 => {
                    let (g, _) = sample(0);
                    let (a, _) = sample(1);
                    [g, g, g, a]
                }
                _ => [sample(0).0, sample(1).0, sample(2).0, sample(3).0],
            };
            rgba.extend_from_slice(&px);
        }
    }
    Ok(Image {
        width,
        height,
        rgba,
    })
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = (
        (p - i16::from(a)).abs(),
        (p - i16::from(b)).abs(),
        (p - i16::from(c)).abs(),
    );
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Encodes 8-bit RGB pixels as a PNG, filtering each row by its first
/// pixel's neighbour; for tests and tools.
pub fn encode_rgb(width: usize, height: usize, rgb: &[u8]) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 3 + 1) * height);
    for y in 0..height {
        // Alternate filters, so decoding exercises them.
        let filter = (y % 5) as u8;
        raw.push(filter);
        let row = &rgb[y * width * 3..(y + 1) * width * 3];
        let prev = if y > 0 {
            &rgb[(y - 1) * width * 3..y * width * 3]
        } else {
            &[][..]
        };
        for i in 0..width * 3 {
            let a = if i >= 3 { row[i - 3] } else { 0 };
            let b = if y > 0 { prev[i] } else { 0 };
            let c = if y > 0 && i >= 3 { prev[i - 3] } else { 0 };
            let pred = match filter {
                0 => 0,
                1 => a,
                2 => b,
                3 => ((u16::from(a) + u16::from(b)) / 2) as u8,
                _ => paeth(a, b, c),
            };
            raw.push(row[i].wrapping_sub(pred));
        }
    }
    let mut out = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut chunk = |kind: &[u8; 4], body: &[u8]| {
        out.extend_from_slice(&(body.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(body);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    };
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&(width as u32).to_be_bytes());
    ihdr.extend_from_slice(&(height as u32).to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    chunk(b"IHDR", &ihdr);
    chunk(
        b"IDAT",
        &miniz_oxide::deflate::compress_to_vec_zlib(&raw, 6),
    );
    chunk(b"IEND", &[]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rgb_round_trips_through_every_filter() {
        let (w, h) = (17, 11);
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (i * 37 % 251) as u8).collect();
        let png = encode_rgb(w, h, &rgb);
        let img = decode(&png).unwrap();
        assert_eq!((img.width, img.height), (w, h));
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                assert_eq!(img.pixel(x, y), [rgb[i], rgb[i + 1], rgb[i + 2], 255]);
            }
        }
        let mut broken = png.clone();
        broken[40] ^= 1;
        assert!(decode(&broken).is_err());
        assert!(decode(b"GIF89a").is_err());
    }
}
