//! A source that stands in for a screen in tests: frames of a pattern that
//! moves one pixel a frame, painted on a thread at the rate asked.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::{
    Capture, CaptureOptions, CaptureSource, Frame, OnFrame, Running, ServiceResult, SourceKind,
};

pub(crate) const PREFIX: &str = "mock:";

/// A pretend display `width`×`height`, to [`start`](crate::start).
pub fn source(width: u32, height: u32) -> CaptureSource {
    CaptureSource {
        id: format!("{PREFIX}display"),
        name: "Mock display".into(),
        kind: SourceKind::Display,
        width,
        height,
    }
}

/// The pattern's pixel at `x`, `y` in frame `n`: BGRA.
pub fn pixel(x: u32, y: u32, n: u32) -> [u8; 4] {
    let x = x.wrapping_add(n);
    [
        (x & 0xff) as u8,
        (y & 0xff) as u8,
        ((x ^ y) & 0xff) as u8,
        0xff,
    ]
}

struct Painter {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Running for Painter {}

impl Drop for Painter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub(crate) fn start(
    source: &CaptureSource,
    options: CaptureOptions,
    mut on_frame: OnFrame,
) -> ServiceResult<Capture> {
    let (width, height) = options.fit(source.width, source.height);
    let interval = Duration::from_secs_f64(1.0 / f64::from(options.frame_rate.max(1)));
    let stop = Arc::new(AtomicBool::new(false));
    let halt = Arc::clone(&stop);
    let thread = std::thread::Builder::new()
        .name("viso-screen-capture-mock".into())
        .spawn(move || {
            let stride = width as usize * 4;
            let mut pixels = vec![0u8; stride * height as usize];
            let mut n = 0u32;
            while !halt.load(Ordering::Relaxed) {
                for y in 0..height {
                    for x in 0..width {
                        let at = y as usize * stride + x as usize * 4;
                        pixels[at..at + 4].copy_from_slice(&pixel(x, y, n));
                    }
                }
                on_frame(&Frame {
                    width,
                    height,
                    stride,
                    pixels: &pixels,
                    time_ns: crate::now_ns(),
                });
                n = n.wrapping_add(1);
                std::thread::sleep(interval);
            }
        })
        .map_err(|e| crate::ServiceError::Failed(e.to_string()))?;
    Ok(Capture::new(Painter {
        stop,
        thread: Some(thread),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    #[test]
    fn the_mock_paints_moving_frames_until_dropped() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let s = Arc::clone(&seen);
        let capture = crate::start(
            &source(64, 32),
            CaptureOptions {
                frame_rate: 200,
                max_size: Some((32, 32)),
                ..CaptureOptions::default()
            },
            Box::new(move |f| {
                assert_eq!((f.width, f.height), (32, 16));
                s.lock().unwrap().push(f.row(3)[..4].to_vec());
            }),
        )
        .unwrap();
        while seen.lock().unwrap().len() < 3 {
            std::thread::sleep(Duration::from_millis(2));
        }
        drop(capture);
        let after = seen.lock().unwrap().len();
        std::thread::sleep(Duration::from_millis(20));
        let frames = seen.lock().unwrap();
        assert_eq!(frames.len(), after, "no frame after the drop");
        assert_eq!(frames[0], pixel(0, 3, 0));
        assert_eq!(frames[1], pixel(0, 3, 1));
    }
}
