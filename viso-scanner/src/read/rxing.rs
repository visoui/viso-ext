//! Codes read in pure Rust, by rxing's readers: one binarized picture,
//! each two-dimensional format's reader, then the barcode readers.

use std::collections::HashSet;

use rxing::common::HybridBinarizer;
use rxing::multi::MultipleBarcodeReader;
use rxing::{BarcodeFormat, BinaryBitmap, DecodeHints, Luma8Source, RXingResult, Reader};

use crate::code::{Code, Format, Point, quad, wants};
use crate::picture::Luma;

/// The codes of `formats` (every one when empty) in `luma`, placed in the
/// picture it was taken from. `harder` for a still picture: every row is
/// read, and the picture turned for upright barcodes.
pub(crate) fn read(luma: &Luma, formats: &[Format], harder: bool) -> Vec<Code> {
    let Ok(source) = Luma8Source::new_with_slice(&luma.data, luma.width, luma.height) else {
        return Vec::new();
    };
    let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(source));
    let hints = DecodeHints {
        TryHarder: Some(harder),
        PossibleFormats: (!formats.is_empty()).then(|| {
            formats
                .iter()
                .flat_map(|&f| theirs(f))
                .copied()
                .collect::<HashSet<_>>()
        }),
        ..DecodeHints::default()
    };
    let mut found: Vec<RXingResult> = Vec::new();
    if wants(formats, Format::Qr) || wants(formats, Format::MicroQr) {
        found.extend(
            rxing::qrcode::cpp_port::QrReader
                .decode_multiple_with_hints(&mut bitmap, &hints)
                .unwrap_or_default(),
        );
    }
    if wants(formats, Format::DataMatrix) {
        found.extend(rxing::datamatrix::DataMatrixReader.decode_with_hints(&mut bitmap, &hints));
    }
    if wants(formats, Format::Aztec) {
        found.extend(rxing::aztec::AztecReader.decode_with_hints(&mut bitmap, &hints));
    }
    if wants(formats, Format::Pdf417) {
        found.extend(
            rxing::pdf417::PDF417Reader
                .decode_multiple_with_hints(&mut bitmap, &hints)
                .unwrap_or_default(),
        );
    }
    if formats.is_empty() || formats.iter().any(|f| f.is_linear()) {
        found.extend(
            rxing::oned::MultiFormatOneDReader::new(&hints).decode_with_hints(&mut bitmap, &hints),
        );
    }
    let mut codes: Vec<Code> = Vec::with_capacity(found.len());
    for result in found {
        let Some(format) = ours(*result.getBarcodeFormat()) else {
            continue;
        };
        if !wants(formats, format) {
            continue;
        }
        let points: Vec<Point> = result
            .getPoints()
            .iter()
            .map(|p| Point::new(p.x, p.y))
            .collect();
        let Some(corners) = corners(luma, format, &points) else {
            continue;
        };
        let scale = luma.scale as f32;
        let code = Code {
            format,
            text: result.getText().to_owned(),
            corners: corners.map(|p| Point::new(p.x * scale, p.y * scale)),
        };
        // Two readers of one symbol, as a QR code's two detectors may be.
        if !codes
            .iter()
            .any(|c| c.format == code.format && c.text == code.text)
        {
            codes.push(code);
        }
    }
    codes
}

/// The corners of a code of `format` its reader placed at `points`: a
/// symbol's outline, or a barcode's height found round the row it was read
/// across.
fn corners(luma: &Luma, format: Format, points: &[Point]) -> Option<[Point; 4]> {
    let first = *points.first()?;
    if format.is_linear() {
        let last = *points.last()?;
        return Some(barcode(luma, first, last));
    }
    quad(points, first)
}

/// The corners of the barcode read across from `start` to `end`: the rows
/// up and down it whose light and dark match the one read.
fn barcode(luma: &Luma, start: Point, end: Point) -> [Point; 4] {
    let (dx, dy) = (end.x - start.x, end.y - start.y);
    let length = dx.hypot(dy);
    if length < 2.0 {
        return [start, end, end, start];
    }
    let samples = (length as usize).clamp(16, 2048);
    // Down the picture, across the bars.
    let (nx, ny) = (-dy / length, dx / length);
    let row = |offset: f32, out: &mut Vec<u8>| -> bool {
        out.clear();
        for i in 0..samples {
            let t = i as f32 / (samples - 1) as f32;
            let x = start.x + dx * t + nx * offset;
            let y = start.y + dy * t + ny * offset;
            if x < 0.0 || y < 0.0 || x >= luma.width as f32 || y >= luma.height as f32 {
                return false;
            }
            out.push(luma.data[y as usize * luma.width as usize + x as usize]);
        }
        true
    };
    let mut read = Vec::with_capacity(samples);
    if !row(0.0, &mut read) {
        return [start, end, end, start];
    }
    let mean = read.iter().map(|&v| u32::from(v)).sum::<u32>() / samples as u32;
    let dark: Vec<bool> = read.iter().map(|&v| u32::from(v) < mean).collect();
    let mut other = Vec::with_capacity(samples);
    let mut reach = |sign: f32| -> f32 {
        let mut reached = 0.0;
        let mut offset = 1.0;
        while offset <= length {
            if !row(sign * offset, &mut other) {
                break;
            }
            let same = other
                .iter()
                .zip(&dark)
                .filter(|&(&v, &d)| (u32::from(v) < mean) == d)
                .count();
            if same * 5 < samples * 4 {
                break;
            }
            reached = offset;
            offset += 1.0;
        }
        reached
    };
    let (up, down) = (reach(-1.0), reach(1.0));
    let at = |p: Point, offset: f32| Point::new(p.x + nx * offset, p.y + ny * offset);
    [at(start, -up), at(end, -up), at(end, down), at(start, down)]
}

/// rxing's formats that read as `format`.
fn theirs(format: Format) -> &'static [BarcodeFormat] {
    match format {
        Format::Aztec => &[BarcodeFormat::AZTEC],
        Format::Codabar => &[BarcodeFormat::CODABAR],
        Format::Code39 => &[BarcodeFormat::CODE_39],
        Format::Code93 => &[BarcodeFormat::CODE_93],
        Format::Code128 => &[BarcodeFormat::CODE_128],
        Format::DataBar => &[BarcodeFormat::RSS_14],
        Format::DataBarExpanded => &[BarcodeFormat::RSS_EXPANDED],
        Format::DataMatrix => &[BarcodeFormat::DATA_MATRIX],
        Format::Ean8 => &[BarcodeFormat::EAN_8],
        Format::Ean13 => &[BarcodeFormat::EAN_13],
        Format::Itf => &[BarcodeFormat::ITF],
        Format::MicroQr => &[
            BarcodeFormat::MICRO_QR_CODE,
            BarcodeFormat::RECTANGULAR_MICRO_QR_CODE,
        ],
        Format::Pdf417 => &[BarcodeFormat::PDF_417],
        Format::Qr => &[BarcodeFormat::QR_CODE],
        Format::UpcA => &[BarcodeFormat::UPC_A],
        Format::UpcE => &[BarcodeFormat::UPC_E],
    }
}

/// The format rxing's `format` reads as.
fn ours(format: BarcodeFormat) -> Option<Format> {
    Format::ALL
        .into_iter()
        .find(|&f| theirs(f).contains(&format))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::drawn;
    use crate::picture::Picture;

    #[test]
    fn codes_of_each_kind_are_read_where_they_lie() {
        let (w, h) = (800usize, 600usize);
        let mut grey = vec![128u8; w * h];
        drawn(
            &mut grey,
            w,
            BarcodeFormat::QR_CODE,
            "first",
            (200, 200),
            (40, 40),
        );
        drawn(
            &mut grey,
            w,
            BarcodeFormat::QR_CODE,
            "second",
            (200, 200),
            (300, 40),
        );
        drawn(
            &mut grey,
            w,
            BarcodeFormat::EAN_13,
            "4006381333931",
            (300, 100),
            (400, 400),
        );
        let mut luma = Luma::default();
        assert!(luma.fill(&Picture::luma(w as u32, h as u32, &grey), 1920));
        let codes = read(&luma, &[], false);
        let texts: Vec<_> = codes.iter().map(|c| (c.format, c.text.as_str())).collect();
        assert!(texts.contains(&(Format::Qr, "first")), "{texts:?}");
        assert!(texts.contains(&(Format::Qr, "second")), "{texts:?}");
        assert!(
            texts.contains(&(Format::Ean13, "4006381333931")),
            "{texts:?}"
        );
        let first = codes.iter().find(|c| c.text == "first").unwrap();
        let c = first.center();
        assert!(
            (c.x - 140.0).abs() < 4.0 && (c.y - 140.0).abs() < 4.0,
            "{c:?}"
        );
        // Clockwise from its top left.
        let [tl, tr, br, bl] = first.corners;
        assert!(tl.x < tr.x && tl.y < bl.y && br.x > bl.x && br.y > tr.y);
        // The barcode reaches up and down its bars, not across the row
        // alone.
        let bars = codes.iter().find(|c| c.format == Format::Ean13).unwrap();
        let tall = bars.corners[3].y - bars.corners[0].y;
        assert!(tall > 80.0, "{:?}", bars.corners);
        // Asking for one format leaves the others.
        let only = read(&luma, &[Format::Ean13], false);
        assert_eq!(only.len(), 1);
        assert_eq!(only[0].format, Format::Ean13);
    }

    #[test]
    fn a_halved_picture_places_its_codes_in_the_whole() {
        let (w, h) = (1600usize, 1200usize);
        // On paper, aimed at: a Data Matrix brings no quiet zone of its
        // own, and a camera's picture is searched from its middle.
        let mut grey = vec![220u8; w * h];
        drawn(
            &mut grey,
            w,
            BarcodeFormat::DATA_MATRIX,
            "matrix",
            (300, 300),
            (700, 500),
        );
        let mut luma = Luma::default();
        assert!(luma.fill(&Picture::luma(w as u32, h as u32, &grey), 800));
        assert_eq!(luma.scale, 2);
        let codes = read(&luma, &[], false);
        assert_eq!(codes.len(), 1, "{codes:?}");
        let c = codes[0].center();
        assert!(
            (c.x - 850.0).abs() < 8.0 && (c.y - 650.0).abs() < 8.0,
            "{c:?}"
        );
    }

    #[test]
    fn a_picture_without_codes_reads_none() {
        let grey = vec![128u8; 640 * 480];
        let mut luma = Luma::default();
        assert!(luma.fill(&Picture::luma(640, 480, &grey), 1920));
        assert!(read(&luma, &[], true).is_empty());
    }
}
