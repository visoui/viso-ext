//! A `.vs` view shows a `CodeScanner` and hears each code it reads, with
//! no Rust of the app's own; the pictures are offered as a camera's would
//! be.

#![cfg(feature = "dsl")]

use std::time::{Duration, Instant};

use rxing::{BarcodeFormat, MultiFormatWriter, Writer};
use viso::__test_support::{DrivenApp, drive_accessible};
use viso::prelude::*;
use viso_scanner::Picture;

const STEP: Duration = Duration::from_millis(16);

struct App;

impl Application for App {
    fn new(_cx: &mut AppCx) -> Self {
        App
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/scan.vs")(cx);
    }
}

/// A grey picture `size` square with a QR code of `text` in its middle.
fn picture(size: usize, text: &str) -> Vec<u8> {
    let mut grey = vec![200u8; size * size];
    let matrix = MultiFormatWriter
        .encode(text, &BarcodeFormat::QR_CODE, 240, 240)
        .unwrap();
    let at = (size - matrix.getWidth() as usize) / 2;
    for y in 0..matrix.getHeight() as usize {
        for x in 0..matrix.getWidth() as usize {
            grey[(at + y) * size + at + x] = if matrix.get(x as u32, y as u32) {
                20
            } else {
                235
            };
        }
    }
    grey
}

#[test]
fn a_view_hears_each_code_as_it_comes_into_view() {
    viso_scanner::dsl::offered_only();
    let mut app = drive_accessible::<App>(STEP);
    app.step([], 6);
    assert!(app.says("nothing yet"), "{:?}", app.published());
    let code = picture(640, "hello");
    let blank = vec![200u8; 640 * 640];
    let mut time = Duration::ZERO;
    offer_until(&mut app, &code, &mut time, "#1 qr hello 4");
    // Its outline is drawn round it, over the picture.
    app.step([], 2);
    let (_, _, bgra) = app.pixels().expect("a drawn frame");
    let outline = bgra
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| p[1] > p[2].saturating_add(60) && p[1] > p[0].saturating_add(30))
        .count();
    assert!(outline > 200, "{outline} texels of outline");
    // Seen again at once, it is the same code: told once.
    for _ in 0..5 {
        offer(&mut app, &code, &mut time, Duration::from_millis(100));
    }
    assert!(app.says("#1 qr hello 4"), "{:?}", app.published());
    // Out of view for over a second, it is new again.
    offer(&mut app, &blank, &mut time, Duration::from_secs(2));
    offer_until(&mut app, &code, &mut time, "#2 qr hello 4");
}

/// Offers `grey` captured `after` the last picture, and lets the view hear
/// what it read.
fn offer<A: Application>(
    app: &mut DrivenApp<A>,
    grey: &[u8],
    time: &mut Duration,
    after: Duration,
) {
    *time += after;
    viso_scanner::dsl::offer(&Picture::luma(640, 640, grey), *time);
    std::thread::sleep(Duration::from_millis(20));
    app.step([], 2);
}

/// Offers `grey` until the view says `until`.
fn offer_until<A: Application>(
    app: &mut DrivenApp<A>,
    grey: &[u8],
    time: &mut Duration,
    until: &str,
) {
    let started = Instant::now();
    while !app.says(until) {
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{until:?} never shown: {:?}",
            app.published()
        );
        offer(app, grey, time, Duration::from_millis(100));
    }
}

struct Documented;

impl Application for Documented {
    fn new(_cx: &mut AppCx) -> Self {
        Documented
    }

    fn build(&mut self, cx: &mut BuildCx<'_>) {
        viso::view!("fixtures/documented.vs")(cx);
    }
}

#[test]
fn the_documented_scanner_tells_the_code_and_stops() {
    viso_scanner::dsl::offered_only();
    let mut app = drive_accessible::<Documented>(STEP);
    app.step([], 6);
    assert!(
        app.says("Point the camera at a code"),
        "{:?}",
        app.published()
    );
    let code = picture(640, "documented");
    let mut time = Duration::ZERO;
    offer_until(&mut app, &code, &mut time, "qr: documented");
}
