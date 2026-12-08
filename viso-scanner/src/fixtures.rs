//! Codes drawn for the tests to read, written by rxing's encoders.

use rxing::{BarcodeFormat, MultiFormatWriter, Writer};

/// `text` as `format`, `size` texels across with its quiet zone, drawn dark
/// on light at `at` in the grey picture `picture`, `width` texels across.
pub(crate) fn drawn(
    picture: &mut [u8],
    width: usize,
    format: BarcodeFormat,
    text: &str,
    size: (i32, i32),
    at: (usize, usize),
) {
    let matrix = MultiFormatWriter
        .encode(text, &format, size.0, size.1)
        .expect("an encodable code");
    for y in 0..matrix.getHeight() as usize {
        for x in 0..matrix.getWidth() as usize {
            picture[(at.1 + y) * width + at.0 + x] = if matrix.get(x as u32, y as u32) {
                20
            } else {
                235
            };
        }
    }
}

/// The grey picture `grey`, `width` by `height`, as a PNG file.
pub(crate) fn png(width: u32, height: u32, grey: &[u8]) -> Vec<u8> {
    let bgra: Vec<u8> = grey.iter().flat_map(|&v| [v, v, v, 255]).collect();
    viso_image::Image::from_bgra8(width, height, &bgra).to_png()
}
