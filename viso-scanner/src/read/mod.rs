//! Reading the codes in a picture: Vision on Apple's systems, rxing's
//! readers in pure Rust everywhere else.

use viso_common::{Reply, ServiceError, ServiceResult};

use crate::code::{Code, Format};
use crate::picture::{Luma, Picture};

#[cfg(any(not(target_vendor = "apple"), test))]
mod rxing;
#[cfg(target_vendor = "apple")]
mod vision;

/// The longest side a still picture is read at in pure Rust: one past it
/// is halved until it fits.
#[cfg(any(not(target_vendor = "apple"), test))]
const STILL: u32 = 2400;

/// The longest side a camera's picture is kept at to be read: Vision reads
/// it whole; pure Rust halves a picture past full HD, and on the web, where
/// it reads on the page's thread, past 800 texels.
pub(crate) const LIVE: u32 = if cfg!(target_vendor = "apple") {
    4096
} else if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
    800
} else {
    1920
};

/// The codes of `formats` (every format when empty) in `picture`, read as
/// a still picture is: with the time it takes, on the calling thread.
///
/// Apple's systems read it with Vision, the others with rxing, a pure-Rust
/// port of ZXing; the codes are placed in `picture`'s texels either way.
pub fn read(picture: &Picture<'_>, formats: &[Format]) -> Vec<Code> {
    #[cfg(target_vendor = "apple")]
    {
        vision::read(picture, formats)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        still(picture, formats)
    }
}

/// The codes in `picture`, read by rxing as a still picture is.
#[cfg(any(not(target_vendor = "apple"), test))]
fn still(picture: &Picture<'_>, formats: &[Format]) -> Vec<Code> {
    let mut luma = Luma::default();
    if !luma.fill(picture, STILL) {
        return Vec::new();
    }
    rxing::read(&luma, formats, true)
}

/// The codes of `formats` (every format when empty) in the image file
/// `bytes`, read on a thread of its own as [`read`] reads a picture.
///
/// Apple's systems decode it with ImageIO (HEIC among the rest) and turn
/// it upright as its metadata says; the others decode PNG, JPEG, WebP, GIF,
/// BMP and QOI. A file that does not decode answers
/// [`ServiceError::Failed`].
pub fn read_image(bytes: Vec<u8>, formats: &[Format]) -> Reply<Vec<Code>> {
    let formats = formats.to_vec();
    run(move || image(&bytes, &formats))
}

/// The codes in a camera's picture, kept as its luma: read quickly, as
/// another picture follows.
pub(crate) fn live(luma: &Luma, formats: &[Format]) -> Vec<Code> {
    #[cfg(target_vendor = "apple")]
    {
        let scale = luma.scale as f32;
        let mut codes = vision::read(&luma.picture(), formats);
        for code in &mut codes {
            for corner in &mut code.corners {
                corner.x *= scale;
                corner.y *= scale;
            }
        }
        codes
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        rxing::read(luma, formats, false)
    }
}

fn image(bytes: &[u8], formats: &[Format]) -> ServiceResult<Vec<Code>> {
    let undecoded = || ServiceError::Failed("the image could not be decoded".into());
    #[cfg(target_vendor = "apple")]
    {
        vision::read_file(bytes, formats).ok_or_else(undecoded)
    }
    #[cfg(not(target_vendor = "apple"))]
    {
        decoded(bytes, formats).ok_or_else(undecoded)
    }
}

/// The codes in the image file `bytes`, decoded in pure Rust; `None` when
/// it does not decode.
#[cfg(any(not(target_vendor = "apple"), test))]
fn decoded(bytes: &[u8], formats: &[Format]) -> Option<Vec<Code>> {
    let image = viso_image::decode_raster(bytes).ok()?;
    let rgba = image.to_straight_rgba8()?;
    Some(still(
        &Picture::rgba(image.width, image.height, &rgba),
        formats,
    ))
}

/// `work` on a thread of its own, its answer the reply's; at once on the
/// web, which runs no threads.
fn run<T: Send + 'static>(work: impl FnOnce() -> ServiceResult<T> + Send + 'static) -> Reply<T> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    {
        Reply::ready(work())
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    {
        let (done, reply) = viso_common::reply();
        let spawned = std::thread::Builder::new()
            .name("viso-scanner".into())
            .spawn(move || done.complete(work()));
        match spawned {
            Ok(_) => reply,
            Err(error) => Reply::err(ServiceError::Failed(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixtures::drawn;

    #[test]
    fn an_image_file_is_read() {
        let (w, h) = (300usize, 300usize);
        let mut grey = vec![255u8; w * h];
        drawn(
            &mut grey,
            w,
            ::rxing::BarcodeFormat::QR_CODE,
            "from a file",
            (200, 200),
            (50, 50),
        );
        let png = crate::fixtures::png(w as u32, h as u32, &grey);
        let mut reply = read_image(png, &[]);
        let codes = loop {
            if let Some(answer) = reply.try_take() {
                break answer.expect("a decoded image");
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert_eq!(codes.len(), 1, "{codes:?}");
        assert_eq!(codes[0].text, "from a file");
        let mut bad = read_image(b"not an image".to_vec(), &[]);
        let answer = loop {
            if let Some(answer) = bad.try_take() {
                break answer;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        };
        assert!(matches!(answer, Err(ServiceError::Failed(_))));
    }

    #[test]
    fn an_image_file_is_decoded_and_read_in_pure_rust() {
        let (w, h) = (400usize, 200usize);
        let mut grey = vec![255u8; w * h];
        drawn(
            &mut grey,
            w,
            ::rxing::BarcodeFormat::CODE_128,
            "PURE-RUST",
            (300, 100),
            (50, 50),
        );
        let png = crate::fixtures::png(w as u32, h as u32, &grey);
        let codes = decoded(&png, &[]).expect("a decoded image");
        assert_eq!(codes.len(), 1, "{codes:?}");
        assert_eq!(
            (codes[0].format, codes[0].text.as_str()),
            (Format::Code128, "PURE-RUST")
        );
        assert_eq!(decoded(b"not an image", &[]), None);
    }
}
