//! Decoding real files through the platform's decoder: files coded by
//! `ffmpeg` from the mock pattern (B-frames and a sync frame every twelve,
//! so presentation order differs from decode order and a seek decodes
//! from a sync frame before it), read back frame by frame. Skipped, saying
//! so, where `ffmpeg` is not installed.

#![cfg(not(target_arch = "wasm32"))]

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use viso_video::{Codec, Seek, Transfer, VideoDecoder, mock};

const FPS: u32 = 30;

/// A file in the temporary directory, removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

fn has_ffmpeg() -> bool {
    let found = Command::new("ffmpeg")
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !found {
        eprintln!("ffmpeg is not installed: skipped");
    }
    found
}

/// `frames` of the pattern, `width` × `height`, coded by ffmpeg with
/// `codec_args` into an MP4 named `name`.
fn encode(
    name: &str,
    width: u32,
    height: u32,
    frames: u32,
    wide: bool,
    codec_args: &[&str],
) -> Scratch {
    let path = std::env::temp_dir().join(format!("viso-video-{}-{name}.mp4", std::process::id()));
    let size = format!("{width}x{height}");
    let rate = FPS.to_string();
    let mut child = Command::new("ffmpeg")
        .args(["-y", "-hide_banner", "-loglevel", "error", "-f", "rawvideo"])
        .args(["-pix_fmt", if wide { "p010le" } else { "nv12" }])
        .args(["-s", &size, "-framerate", &rate, "-i", "-"])
        .args(codec_args)
        .arg(&path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("ffmpeg runs");
    let mut stdin = child.stdin.take().unwrap();
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    for n in 0..frames {
        mock::planes(n, width, height, wide, &mut y, &mut uv);
        stdin.write_all(&y).unwrap();
        stdin.write_all(&uv).unwrap();
    }
    drop(stdin);
    assert!(child.wait().unwrap().success(), "ffmpeg coded {name}");
    Scratch(path)
}

#[rustfmt::skip]
const H264: &[&str] = &[
    "-c:v", "libx264", "-preset", "veryfast", "-crf", "14", "-g", "12", "-bf", "2",
    "-pix_fmt", "yuv420p",
    "-vf", "setparams=color_primaries=bt709:color_trc=bt709:colorspace=bt709",
];
#[rustfmt::skip]
const HEVC: &[&str] = &[
    "-c:v", "libx265", "-preset", "fast", "-crf", "14", "-tag:v", "hvc1",
    "-x265-params", "keyint=12:min-keyint=12:bframes=2:log-level=error",
    "-pix_fmt", "yuv420p",
];
#[rustfmt::skip]
const HEVC_PQ: &[&str] = &[
    "-c:v", "libx265", "-preset", "fast", "-crf", "14", "-tag:v", "hvc1",
    "-x265-params", "keyint=12:min-keyint=12:bframes=2:log-level=error",
    "-pix_fmt", "yuv420p10le",
    "-vf", "setparams=color_primaries=bt2020:color_trc=smpte2084:colorspace=bt2020nc",
];

/// Reads every frame of `path` from the start, checking each carries its
/// own index and lies a frame after the last; answers how many there were.
fn read_all(video: &mut VideoDecoder, width: u32, height: u32, wide: bool) -> u32 {
    let dur = 1.0 / f64::from(FPS);
    let mut n = 0;
    while let Some(frame) = video.next_frame().unwrap() {
        let p = &frame.picture;
        assert_eq!((p.width, p.height), (width, height));
        assert_eq!(p.wide, wide);
        assert_eq!(mock::counter(p), Some(n), "frame {n} carries its index");
        let off = (frame.pts.as_secs_f64() - f64::from(n) * dur).abs();
        assert!(off < 0.001, "frame {n} at {:?}", frame.pts);
        n += 1;
    }
    n
}

/// The index the next frame carries.
fn next_index(video: &mut VideoDecoder) -> Option<u32> {
    video
        .next_frame()
        .unwrap()
        .map(|f| mock::counter(&f.picture).expect("an index"))
}

fn round_trip(path: &Path, codec: Codec, wide: bool, transfer: Transfer) {
    let mut video = VideoDecoder::open(path).unwrap();
    let info = *video.info();
    assert_eq!((info.width, info.height), (320, 240));
    assert_eq!(info.codec, codec);
    assert_eq!(info.transfer, transfer);
    assert_eq!(info.bit_depth, if wide { 10 } else { 8 });
    assert!((info.frame_rate - 30.0).abs() < 0.01, "{info:?}");
    assert_eq!(info.frames, Some(60), "{info:?}");
    assert_eq!(read_all(&mut video, 320, 240, wide), 60);

    // Into the middle of a group of pictures, then backwards, then by time.
    video.seek(Seek::Frame(37)).unwrap();
    assert_eq!(
        (0..5)
            .map(|_| next_index(&mut video).unwrap())
            .collect::<Vec<_>>(),
        [37, 38, 39, 40, 41]
    );
    video.seek(Seek::Frame(5)).unwrap();
    assert_eq!(next_index(&mut video), Some(5));
    video.seek(Duration::from_millis(1250)).unwrap();
    assert_eq!(next_index(&mut video), Some(37), "1.25 s shows frame 37");
    video.seek(Seek::Frame(0)).unwrap();
    assert_eq!(next_index(&mut video), Some(0));
    video.seek(Seek::Frame(59)).unwrap();
    assert_eq!(next_index(&mut video), Some(59));
    assert_eq!(next_index(&mut video), None);
    video.seek(Seek::Frame(60)).unwrap();
    assert_eq!(next_index(&mut video), None);

    // Every frame lands exactly.
    for n in (0..60).rev().step_by(7) {
        video.seek(Seek::Frame(u64::from(n))).unwrap();
        assert_eq!(next_index(&mut video), Some(n));
    }
}

#[test]
fn h264_decodes_every_frame_in_order_and_seeks_exactly() {
    if !has_ffmpeg() {
        return;
    }
    let file = encode("h264", 320, 240, 60, false, H264);
    round_trip(&file.0, Codec::H264, false, Transfer::Sdr);
}

#[test]
fn hevc_decodes_every_frame_in_order_and_seeks_exactly() {
    if !has_ffmpeg() {
        return;
    }
    let file = encode("hevc", 320, 240, 60, false, HEVC);
    round_trip(&file.0, Codec::Hevc, false, Transfer::Sdr);
}

#[test]
fn ten_bit_hevc_decodes_to_p010_and_says_pq() {
    if !has_ffmpeg() {
        return;
    }
    let file = encode("hevc10", 320, 240, 60, true, HEVC_PQ);
    round_trip(&file.0, Codec::Hevc, true, Transfer::Pq);
    let mut video = VideoDecoder::open(&file.0).unwrap();
    let frame = video.next_frame().unwrap().unwrap();
    let mut rgba = Vec::new();
    assert!(frame.to_rgba(&mut rgba), "a P010 picture converts");
    assert_eq!(rgba.len(), 320 * 240 * 4);
}

#[test]
fn a_missing_or_garbage_file_does_not_open() {
    assert!(VideoDecoder::open("/nonexistent/viso-video.mp4").is_err());
    let path = std::env::temp_dir().join(format!("viso-video-{}-junk.mp4", std::process::id()));
    std::fs::write(&path, b"not a video at all").unwrap();
    let junk = Scratch(path);
    assert!(VideoDecoder::open(&junk.0).is_err());
}

/// Decode speed at 1080p, printed: every frame of a file read as fast as
/// the decoder goes, its planes touched so none is skipped.
#[test]
fn decode_speed_at_1080p() {
    if !has_ffmpeg() {
        return;
    }
    const FRAMES: u32 = 240;
    for (name, args) in [
        (
            "h264-1080",
            &[
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-g",
                "30",
                "-pix_fmt",
                "yuv420p",
            ][..],
        ),
        (
            "hevc-1080",
            &[
                "-c:v",
                "libx265",
                "-preset",
                "ultrafast",
                "-tag:v",
                "hvc1",
                "-x265-params",
                "keyint=30:log-level=error",
                "-pix_fmt",
                "yuv420p",
            ][..],
        ),
    ] {
        let file = encode(name, 1920, 1080, FRAMES, false, args);
        let mut video = VideoDecoder::open(&file.0).unwrap();
        let started = Instant::now();
        let mut n = 0u32;
        let mut sum = 0u64;
        while let Some(frame) = video.next_frame().unwrap() {
            sum += u64::from(frame.picture.y[n as usize % 1920]);
            n += 1;
        }
        let secs = started.elapsed().as_secs_f64();
        assert_eq!(n, FRAMES);
        let last = {
            video.seek(Seek::Frame(u64::from(FRAMES - 1))).unwrap();
            next_index(&mut video)
        };
        assert_eq!(last, Some(FRAMES - 1));
        let started = Instant::now();
        for k in 0..20u64 {
            video.seek(Seek::Frame(k * 11 % u64::from(FRAMES))).unwrap();
            next_index(&mut video).unwrap();
        }
        let seek_ms = started.elapsed().as_secs_f64() * 1000.0 / 20.0;
        println!(
            "{name}: decoded {n} frames in {secs:.3} s = {:.0} fps; exact seek {seek_ms:.1} ms ({sum})",
            f64::from(n) / secs
        );
    }
}
