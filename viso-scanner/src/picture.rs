//! The pictures codes are read in, and their luma, which the readers take.

use std::fmt;

/// A picture to read codes in: its size, and its texels, lent.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels<'a>,
}

/// The texels of a [`Picture`], row after row from the top.
#[derive(Clone, Copy)]
pub enum Pixels<'a> {
    /// 8-bit luma rows `stride` bytes apart: a camera's Y plane, a grey
    /// image.
    Luma { data: &'a [u8], stride: usize },
    /// BGRA rows `stride` bytes apart.
    Bgra { data: &'a [u8], stride: usize },
    /// RGBA rows `stride` bytes apart.
    Rgba { data: &'a [u8], stride: usize },
}

impl fmt::Debug for Pixels<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (name, data, stride) = match self {
            Pixels::Luma { data, stride } => ("Luma", data, stride),
            Pixels::Bgra { data, stride } => ("Bgra", data, stride),
            Pixels::Rgba { data, stride } => ("Rgba", data, stride),
        };
        f.debug_struct(name)
            .field("data", &data.len())
            .field("stride", stride)
            .finish()
    }
}

impl<'a> Picture<'a> {
    /// A grey picture `width` by `height`, its rows packed in `data`.
    pub fn luma(width: u32, height: u32, data: &'a [u8]) -> Self {
        let stride = width as usize;
        Self {
            width,
            height,
            pixels: Pixels::Luma { data, stride },
        }
    }

    /// A BGRA picture `width` by `height`, its rows packed in `data`.
    pub fn bgra(width: u32, height: u32, data: &'a [u8]) -> Self {
        let stride = width as usize * 4;
        Self {
            width,
            height,
            pixels: Pixels::Bgra { data, stride },
        }
    }

    /// An RGBA picture `width` by `height`, its rows packed in `data`.
    pub fn rgba(width: u32, height: u32, data: &'a [u8]) -> Self {
        let stride = width as usize * 4;
        Self {
            width,
            height,
            pixels: Pixels::Rgba { data, stride },
        }
    }

    /// Its texels, their bytes each and the stride of its rows, if its rows
    /// fit them.
    fn rows(&self) -> Option<(&'a [u8], usize, usize)> {
        let (data, stride, each) = match self.pixels {
            Pixels::Luma { data, stride } => (data, stride, 1),
            Pixels::Bgra { data, stride } | Pixels::Rgba { data, stride } => (data, stride, 4),
        };
        let row = self.width as usize * each;
        let rows = self.height as usize;
        let needed = stride.checked_mul(rows.checked_sub(1)?)?.checked_add(row)?;
        (self.width > 0 && stride >= row && data.len() >= needed).then_some((data, stride, each))
    }
}

/// A picture's luma, owned: what a reader reads, shrunk by halves to fit
/// what it reads well.
#[derive(Debug, Default)]
pub(crate) struct Luma {
    pub(crate) width: u32,
    pub(crate) height: u32,
    /// Packed rows.
    pub(crate) data: Vec<u8>,
    /// The picture's texels to one of these, across.
    pub(crate) scale: u32,
}

impl Luma {
    /// `picture`'s luma, halved until its longer side is at most `longest`,
    /// into this one's buffer; whether its rows fit its texels.
    pub(crate) fn fill(&mut self, picture: &Picture<'_>, longest: u32) -> bool {
        let Some((data, stride, each)) = picture.rows() else {
            return false;
        };
        let mut scale = 1;
        while picture.width.max(picture.height) / scale > longest.max(1) {
            scale *= 2;
        }
        let (width, height) = (picture.width / scale, picture.height / scale);
        if width == 0 || height == 0 {
            return false;
        }
        self.width = width;
        self.height = height;
        self.scale = scale;
        self.data.clear();
        self.data.reserve(width as usize * height as usize);
        let luma = |texel: &[u8]| -> u32 {
            match picture.pixels {
                Pixels::Luma { .. } => u32::from(texel[0]),
                Pixels::Bgra { .. } => {
                    (u32::from(texel[2]) * 77
                        + u32::from(texel[1]) * 150
                        + u32::from(texel[0]) * 29)
                        >> 8
                }
                Pixels::Rgba { .. } => {
                    (u32::from(texel[0]) * 77
                        + u32::from(texel[1]) * 150
                        + u32::from(texel[2]) * 29)
                        >> 8
                }
            }
        };
        let scale = scale as usize;
        let block = (scale * scale) as u32;
        for y in 0..height as usize {
            for x in 0..width as usize {
                let mut sum = 0;
                for dy in 0..scale {
                    let row = (y * scale + dy) * stride;
                    for dx in 0..scale {
                        let at = row + (x * scale + dx) * each;
                        sum += luma(&data[at..at + each]);
                    }
                }
                self.data.push((sum / block) as u8);
            }
        }
        true
    }

    /// Itself as a picture.
    #[cfg(target_vendor = "apple")]
    pub(crate) fn picture(&self) -> Picture<'_> {
        Picture::luma(self.width, self.height, &self.data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luma_comes_from_any_texels_and_halves_to_fit() {
        let bgra = [0, 0, 255, 255, 255, 255, 255, 255];
        let mut luma = Luma::default();
        assert!(luma.fill(&Picture::bgra(2, 1, &bgra), 64));
        assert_eq!((luma.width, luma.height, luma.scale), (2, 1, 1));
        assert_eq!(luma.data, [76, 255], "red is dark, white is white");
        let rgba = [255, 0, 0, 255];
        assert!(luma.fill(&Picture::rgba(1, 1, &rgba), 64));
        assert_eq!(luma.data, [76]);
        // Four by two, its rows padded, halved into two by one.
        let grey = [0, 0, 100, 100, 9, 0, 0, 100, 100, 9];
        let picture = Picture {
            width: 4,
            height: 2,
            pixels: Pixels::Luma {
                data: &grey,
                stride: 5,
            },
        };
        assert!(luma.fill(&picture, 2));
        assert_eq!((luma.width, luma.height, luma.scale), (2, 1, 2));
        assert_eq!(luma.data, [0, 100]);
        // Rows that run past the texels read nothing.
        assert!(!luma.fill(&Picture::luma(4, 3, &grey), 64));
    }
}
