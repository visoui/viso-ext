//! Plays and captures through the machine's own devices: a tone to the
//! default output, and the default input's level, until a quarter of a
//! second has gone through each; a device just woken may take a while.

// A platform without a backend has streams that need no dropping.
#![cfg_attr(not(target_vendor = "apple"), allow(clippy::drop_non_drop))]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::Duration;

use viso_audio::{Config, Direction, PermissionState};

fn main() {
    let devices = viso_audio::devices();
    for device in &devices {
        println!("{device:?}");
    }
    let watch = viso_audio::watch_devices(|| println!("devices changed")).ok();
    if !devices.iter().any(|d| d.direction == Direction::Output) {
        println!("no output; skipped");
        return;
    }

    let played = Arc::new(AtomicU64::new(0));
    let mut phase = 0.0f32;
    let stream = {
        let played = Arc::clone(&played);
        viso_audio::play(&Config::default(), move |frames| {
            let step = 440.0 * std::f32::consts::TAU / frames.sample_rate as f32;
            for frame in frames.samples.chunks_mut(usize::from(frames.channels)) {
                frame.fill(phase.sin() * 0.05);
                phase = (phase + step) % std::f32::consts::TAU;
            }
            played.store(frames.position, Ordering::Relaxed);
        })
        .expect("the default output opens")
    };
    let format = stream.format();
    println!("output {format:?}");
    let quarter = u64::from(format.sample_rate) / 4;
    assert!(
        until(|| played.load(Ordering::Relaxed) > quarter),
        "a quarter of a second played in three: {} frames at {}",
        played.load(Ordering::Relaxed),
        format.sample_rate
    );
    stream.pause();
    std::thread::sleep(Duration::from_millis(100));
    let paused = played.load(Ordering::Relaxed);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(
        played.load(Ordering::Relaxed),
        paused,
        "a paused stream is not called"
    );
    stream.resume();
    std::thread::sleep(Duration::from_millis(200));
    assert!(
        played.load(Ordering::Relaxed) > paused,
        "a resumed stream plays on"
    );
    drop(stream);

    if !matches!(
        viso_audio::permission().try_take(),
        Some(Ok(PermissionState::Granted))
    ) || !devices.iter().any(|d| d.direction == Direction::Input)
    {
        println!("no microphone, or not allowed; capture skipped");
        return;
    }
    for echo_cancellation in [false, true] {
        let peak = Arc::new(AtomicU32::new(0));
        let frames = Arc::new(AtomicU64::new(0));
        let config = Config {
            echo_cancellation,
            ..Config::default()
        };
        let stream = {
            let (peak, frames) = (Arc::clone(&peak), Arc::clone(&frames));
            viso_audio::capture(&config, move |captured| {
                let loudest = captured.samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                peak.fetch_max(loudest.to_bits(), Ordering::Relaxed);
                let channels = u64::from(captured.channels);
                frames.store(
                    captured.position + captured.samples.len() as u64 / channels,
                    Ordering::Relaxed,
                );
            })
            .expect("the default input opens")
        };
        let format = stream.format();
        let quarter = u64::from(format.sample_rate) / 4;
        until(|| frames.load(Ordering::Relaxed) > quarter);
        let got = frames.load(Ordering::Relaxed);
        println!(
            "input {format:?}, echo cancellation {echo_cancellation}: {got} frames, peak {}",
            f32::from_bits(peak.load(Ordering::Relaxed))
        );
        assert!(
            got > u64::from(format.sample_rate) / 4,
            "half a second captured {got} frames"
        );
        assert_eq!(stream.error(), None);
    }
    drop(watch);
}

/// Whether `done` comes true within three seconds.
fn until(done: impl Fn() -> bool) -> bool {
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(3) {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    done()
}
