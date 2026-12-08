//! Codes read by Vision: a barcode request over the picture copied into a
//! pixel buffer, or over an image file ImageIO decoded, turned as its
//! metadata says.

use std::ffi::c_void;
use std::ptr::NonNull;

use objc2::AnyThread;
use objc2::rc::autoreleasepool;
use objc2_core_foundation::{CFData, CFNumber, CFRetained, CFString, CFType};
use objc2_core_graphics::CGImage;
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferCreate, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow,
    CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress,
    kCVPixelFormatType_32BGRA, kCVPixelFormatType_OneComponent8, kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSDictionary, NSString};
use objc2_image_io::{CGImagePropertyOrientation, CGImageSource, kCGImagePropertyOrientation};
use objc2_vision::{
    VNBarcodeObservation, VNBarcodeSymbology, VNDetectBarcodesRequest, VNImageRequestHandler,
    VNRequest,
};

use crate::code::{Code, Format, Point, quad, wants};
use crate::picture::{Picture, Pixels};

/// The codes of `formats` (every one when empty) in `picture`.
pub(crate) fn read(picture: &Picture<'_>, formats: &[Format]) -> Vec<Code> {
    autoreleasepool(|_| {
        let Some(buffer) = pixel_buffer(picture) else {
            return Vec::new();
        };
        // SAFETY: the buffer is a live pixel buffer the handler retains, and
        // the options dictionary is empty.
        let handler = unsafe {
            VNImageRequestHandler::initWithCVPixelBuffer_options(
                VNImageRequestHandler::alloc(),
                &buffer,
                &NSDictionary::new(),
            )
        };
        perform(&handler, formats, picture.width, picture.height)
    })
}

/// The codes of `formats` (every one when empty) in the image file `bytes`,
/// placed in the image turned upright; `None` where ImageIO cannot decode
/// it.
pub(crate) fn read_file(bytes: &[u8], formats: &[Format]) -> Option<Vec<Code>> {
    autoreleasepool(|_| {
        let data = CFData::from_bytes(bytes);
        // SAFETY: no options.
        let source = unsafe { CGImageSource::with_data(&data, None) }?;
        // SAFETY: the first image, no options.
        let image = unsafe { source.image_at_index(0, None) }?;
        let orientation = orientation(&source);
        let (mut width, mut height) = (
            CGImage::width(Some(&image)) as u32,
            CGImage::height(Some(&image)) as u32,
        );
        // Turned a quarter, the upright image is the other way round.
        if (orientation as u32) >= 5 {
            std::mem::swap(&mut width, &mut height);
        }
        // SAFETY: the image is live and retained by the handler; the
        // options dictionary is empty.
        let handler = unsafe {
            VNImageRequestHandler::initWithCGImage_orientation_options(
                VNImageRequestHandler::alloc(),
                &image,
                orientation,
                &NSDictionary::new(),
            )
        };
        Some(perform(&handler, formats, width, height))
    })
}

/// The orientation the first image of `source` is to be shown in.
fn orientation(source: &CGImageSource) -> CGImagePropertyOrientation {
    // SAFETY: the first image's properties, no options.
    let Some(properties) = (unsafe { source.properties_at_index(0, None) }) else {
        return CGImagePropertyOrientation::Up;
    };
    // SAFETY: the key is a live CFString; the value, where there is one,
    // is a CF object the dictionary holds while it is read.
    let value = unsafe {
        let key: &CFString = kCGImagePropertyOrientation;
        let value = properties.value((key as *const CFString).cast::<c_void>());
        value.cast::<CFType>().as_ref()
    };
    let turn = value
        .and_then(|v| v.downcast_ref::<CFNumber>())
        .and_then(CFNumber::as_i32)
        .unwrap_or(1);
    match turn {
        2 => CGImagePropertyOrientation::UpMirrored,
        3 => CGImagePropertyOrientation::Down,
        4 => CGImagePropertyOrientation::DownMirrored,
        5 => CGImagePropertyOrientation::LeftMirrored,
        6 => CGImagePropertyOrientation::Right,
        7 => CGImagePropertyOrientation::RightMirrored,
        8 => CGImagePropertyOrientation::Left,
        _ => CGImagePropertyOrientation::Up,
    }
}

/// Runs a barcode request for `formats` on `handler`'s image, `width` by
/// `height` as Vision sees it.
fn perform(
    handler: &VNImageRequestHandler,
    formats: &[Format],
    width: u32,
    height: u32,
) -> Vec<Code> {
    // SAFETY: a new request, given symbologies Vision names.
    let request = unsafe { VNDetectBarcodesRequest::new() };
    if !formats.is_empty() {
        let asked: Vec<&VNBarcodeSymbology> = formats
            .iter()
            .flat_map(|&f| symbologies(f))
            .flatten()
            .collect();
        // SAFETY: each is one of Vision's symbology names.
        unsafe { request.setSymbologies(&NSArray::from_slice(&asked)) };
    }
    let requests: &VNRequest = &request;
    if handler
        .performRequests_error(&NSArray::from_slice(&[requests]))
        .is_err()
    {
        return Vec::new();
    }
    // SAFETY: the request was performed; its results are its observations.
    let Some(results) = (unsafe { request.results() }) else {
        return Vec::new();
    };
    let mut codes: Vec<Code> = Vec::new();
    for observation in results.iter() {
        let Some(code) = code(&observation, formats, width, height) else {
            continue;
        };
        if !codes
            .iter()
            .any(|c| c.format == code.format && c.text == code.text)
        {
            codes.push(code);
        }
    }
    codes
}

/// The code `observation` saw, placed in a picture `width` by `height`.
fn code(
    observation: &VNBarcodeObservation,
    formats: &[Format],
    width: u32,
    height: u32,
) -> Option<Code> {
    // SAFETY: a performed observation's symbology and payload.
    let (symbology, text) = unsafe { (observation.symbology(), observation.payloadStringValue()) };
    let mut text = text?.to_string();
    let mut format = format(&symbology)?;
    // A UPC-A is the EAN-13 that starts with a zero.
    if format == Format::Ean13
        && text.len() == 13
        && text.starts_with('0')
        && wants(formats, Format::UpcA)
    {
        format = Format::UpcA;
        text.remove(0);
    }
    if !wants(formats, format) {
        return None;
    }
    // Vision's space runs up from the bottom left, from 0 to 1.
    let (w, h) = (width as f32, height as f32);
    let at = |p: objc2_core_foundation::CGPoint| Point::new(p.x as f32 * w, (1.0 - p.y as f32) * h);
    // SAFETY: a performed observation's corners.
    let points = unsafe {
        [
            at(observation.topLeft()),
            at(observation.topRight()),
            at(observation.bottomRight()),
            at(observation.bottomLeft()),
        ]
    };
    let corners = quad(&points, points[0]).unwrap_or(points);
    Some(Code {
        format,
        text,
        corners,
    })
}

/// The format of Vision's `symbology`.
fn format(symbology: &NSString) -> Option<Format> {
    Format::ALL.into_iter().find(|&f| {
        symbologies(f)
            .iter()
            .any(|s| s.is_some_and(|s| s == symbology))
    })
}

/// Vision's symbologies that read as `format`; one the system lacks is
/// `None`.
fn symbologies(format: Format) -> Vec<Option<&'static VNBarcodeSymbology>> {
    use objc2_vision::*;
    // SAFETY: Vision's constant names, weakly linked: `None` on a system
    // without one.
    unsafe {
        match format {
            Format::Aztec => vec![VNBarcodeSymbologyAztec],
            Format::Codabar => vec![VNBarcodeSymbologyCodabar],
            Format::Code39 => vec![
                VNBarcodeSymbologyCode39,
                VNBarcodeSymbologyCode39Checksum,
                VNBarcodeSymbologyCode39FullASCII,
                VNBarcodeSymbologyCode39FullASCIIChecksum,
            ],
            Format::Code93 => vec![VNBarcodeSymbologyCode93, VNBarcodeSymbologyCode93i],
            Format::Code128 => vec![VNBarcodeSymbologyCode128],
            Format::DataBar => vec![
                VNBarcodeSymbologyGS1DataBar,
                VNBarcodeSymbologyGS1DataBarLimited,
            ],
            Format::DataBarExpanded => vec![VNBarcodeSymbologyGS1DataBarExpanded],
            Format::DataMatrix => vec![VNBarcodeSymbologyDataMatrix],
            Format::Ean8 => vec![VNBarcodeSymbologyEAN8],
            Format::Ean13 | Format::UpcA => vec![VNBarcodeSymbologyEAN13],
            Format::Itf => vec![
                VNBarcodeSymbologyI2of5,
                VNBarcodeSymbologyI2of5Checksum,
                VNBarcodeSymbologyITF14,
            ],
            Format::MicroQr => vec![VNBarcodeSymbologyMicroQR],
            Format::Pdf417 => vec![VNBarcodeSymbologyPDF417, VNBarcodeSymbologyMicroPDF417],
            Format::Qr => vec![VNBarcodeSymbologyQR],
            Format::UpcE => vec![VNBarcodeSymbologyUPCE],
        }
    }
}

/// `picture` copied into a pixel buffer Vision reads: grey for luma, BGRA
/// otherwise.
fn pixel_buffer(picture: &Picture<'_>) -> Option<CFRetained<CVPixelBuffer>> {
    let (data, stride, each, swap, format) = match picture.pixels {
        Pixels::Luma { data, stride } => (data, stride, 1, false, kCVPixelFormatType_OneComponent8),
        Pixels::Bgra { data, stride } => (data, stride, 4, false, kCVPixelFormatType_32BGRA),
        Pixels::Rgba { data, stride } => (data, stride, 4, true, kCVPixelFormatType_32BGRA),
    };
    let (width, height) = (picture.width as usize, picture.height as usize);
    let row = width * each;
    if width == 0 || height == 0 || stride < row || data.len() < stride * (height - 1) + row {
        return None;
    }
    let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
    // SAFETY: `out` receives a +1 buffer on success; no attributes.
    let made =
        unsafe { CVPixelBufferCreate(None, width, height, format, None, NonNull::from(&mut out)) };
    if made != kCVReturnSuccess {
        return None;
    }
    // SAFETY: a buffer `CVPixelBufferCreate` made, owned from here.
    let buffer = unsafe { CFRetained::from_raw(NonNull::new(out)?) };
    let flags = CVPixelBufferLockFlags(0);
    // SAFETY: the buffer is locked while its memory is written, `height`
    // rows of its own stride, each at least `row` bytes.
    unsafe {
        if CVPixelBufferLockBaseAddress(&buffer, flags) != kCVReturnSuccess {
            return None;
        }
        let base = CVPixelBufferGetBaseAddress(&buffer).cast::<u8>();
        let pitch = CVPixelBufferGetBytesPerRow(&buffer);
        if !base.is_null() && pitch >= row {
            for y in 0..height {
                let from = &data[y * stride..y * stride + row];
                let to = std::slice::from_raw_parts_mut(base.add(y * pitch), row);
                to.copy_from_slice(from);
                if swap {
                    for texel in to.as_chunks_mut::<4>().0 {
                        texel.swap(0, 2);
                    }
                }
            }
        }
        CVPixelBufferUnlockBaseAddress(&buffer, flags);
        if base.is_null() || pitch < row {
            return None;
        }
    }
    Some(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::drawn;
    use rxing::BarcodeFormat;

    #[test]
    fn vision_reads_codes_in_grey_and_colour() {
        let (w, h) = (800usize, 600usize);
        let mut grey = vec![128u8; w * h];
        drawn(
            &mut grey,
            w,
            BarcodeFormat::QR_CODE,
            "vision",
            (200, 200),
            (40, 40),
        );
        drawn(
            &mut grey,
            w,
            BarcodeFormat::EAN_13,
            "4006381333931",
            (300, 100),
            (400, 400),
        );
        let codes = read(&Picture::luma(w as u32, h as u32, &grey), &[]);
        let texts: Vec<_> = codes.iter().map(|c| (c.format, c.text.as_str())).collect();
        assert!(texts.contains(&(Format::Qr, "vision")), "{texts:?}");
        assert!(
            texts.contains(&(Format::Ean13, "4006381333931")),
            "{texts:?}"
        );
        let qr = codes.iter().find(|c| c.format == Format::Qr).unwrap();
        let c = qr.center();
        assert!(
            (c.x - 140.0).abs() < 6.0 && (c.y - 140.0).abs() < 6.0,
            "{c:?}"
        );
        let [tl, tr, br, bl] = qr.corners;
        assert!(
            tl.x < tr.x && tl.y < bl.y && br.x > bl.x && br.y > tr.y,
            "{:?}",
            qr.corners
        );
        // The same picture as RGBA, asked for QR codes alone.
        let rgba: Vec<u8> = grey.iter().flat_map(|&v| [v, v, v, 255]).collect();
        let only = read(&Picture::rgba(w as u32, h as u32, &rgba), &[Format::Qr]);
        assert_eq!(only.len(), 1, "{only:?}");
        assert_eq!(only[0].text, "vision");
    }
}
