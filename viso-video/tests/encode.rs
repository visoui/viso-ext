//! Pictures coded by the platform's encoder and read back: files and
//! streams that `ffprobe` and `ffmpeg` take as they are, each picture's
//! index stamped into it in blocks and found again after coding.
//!
//! Where the platform has no encoder, or `ffmpeg` is not installed, a test
//! says so and passes.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use viso_video::{
    Codec, EncoderConfig, H264Profile, Nv12, Packet, Picture, StreamEncoder, Transfer,
    VideoEncoder, VideoError, YuvMatrix,
};

/// Bits of the index stamped into each picture.
const BITS: u32 = 10;
/// A stamp block's side, in pixels.
const BLOCK: usize = 32;

fn tool(name: &str) -> bool {
    Command::new(name)
        .arg("-version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("viso-video-encode-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

/// Picture `n`'s planes: a gradient that drifts with `n`, the index's bits
/// in a row of blocks along the top, black or white.
fn planes(n: u32, w: usize, h: usize, wide: bool) -> (Vec<u8>, Vec<u8>) {
    let bytes = if wide { 2 } else { 1 };
    let mut y = vec![0u8; w * h * bytes];
    let mut uv = vec![0u8; w * h / 2 * bytes];
    let put = |plane: &mut [u8], i: usize, v8: u32| {
        if wide {
            let v = ((v8 * 4) << 6) as u16;
            plane[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        } else {
            plane[i] = v8 as u8;
        }
    };
    for r in 0..h {
        for c in 0..w {
            let block = c / BLOCK;
            let v = if r < BLOCK && block < BITS as usize {
                if n >> block & 1 == 1 { 235 } else { 16 }
            } else {
                16 + ((c + r + n as usize * 4) % 220) as u32
            };
            put(&mut y, r * w + c, v);
        }
    }
    for r in 0..h / 2 {
        for c in 0..w / 2 {
            let (cb, cr) = if r < BLOCK / 2 {
                (128, 128)
            } else {
                (64 + ((c + n as usize) % 128) as u32, 64 + (r % 128) as u32)
            };
            put(&mut uv, r * w + c * 2, cb);
            put(&mut uv, r * w + c * 2 + 1, cr);
        }
    }
    (y, uv)
}

fn nv12<'a>(
    y: &'a [u8],
    uv: &'a [u8],
    w: usize,
    h: usize,
    wide: bool,
    transfer: Transfer,
) -> Nv12<'a> {
    let stride = w * if wide { 2 } else { 1 };
    Nv12 {
        width: w as u32,
        height: h as u32,
        y,
        y_stride: stride,
        uv,
        uv_stride: stride,
        matrix: if wide {
            YuvMatrix::Bt2020
        } else {
            YuvMatrix::Bt709
        },
        full_range: false,
        left_chroma: true,
        wide,
        transfer,
    }
}

/// The index stamped in a gray picture.
fn stamp(gray: &[u8], w: usize) -> u32 {
    (0..BITS).fold(0, |n, b| {
        let at = (BLOCK / 2) * w + b as usize * BLOCK + BLOCK / 2;
        n | (u32::from(gray[at] > 128) << b)
    })
}

/// The pictures `ffmpeg` decodes from `path`, as gray rows.
fn decoded(path: &Path, w: usize, h: usize) -> Vec<Vec<u8>> {
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(path)
        .args(["-f", "rawvideo", "-pix_fmt", "gray", "-"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.chunks_exact(w * h).map(<[u8]>::to_vec).collect()
}

fn probe(path: &Path, entries: &str) -> String {
    let out = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            entries,
        ])
        .args(["-of", "default=noprint_wrappers=1"])
        .arg(path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

/// The pictures `ffprobe` finds a decoder can begin at.
fn keyframes(path: &Path) -> Vec<usize> {
    probe(path, "frame=key_frame")
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "key_frame=1")
        .map(|(i, _)| i)
        .collect()
}

/// Opens the encoder, or says why the test passes without one.
fn open<T>(made: Result<T, VideoError>) -> Option<T> {
    match made {
        Ok(e) => Some(e),
        Err(VideoError::Unsupported) => {
            eprintln!("no encoder on this platform; skipped");
            None
        }
        Err(e) => panic!("{e}"),
    }
}

fn pts(i: u32, fps: f64) -> Duration {
    Duration::from_secs_f64(f64::from(i) / fps)
}

fn file_round_trip(name: &str, config: EncoderConfig, frames: u32) -> Option<PathBuf> {
    if !tool("ffmpeg") {
        eprintln!("ffmpeg not installed; skipped");
        return None;
    }
    let (w, h) = (config.width as usize, config.height as usize);
    let wide = config.depth() == 10;
    let path = scratch(name);
    let mut video = open(VideoEncoder::create(&path, config))?;
    for i in 0..frames {
        let (y, uv) = planes(i, w, h, wide);
        video
            .push(
                Picture::Nv12(nv12(&y, &uv, w, h, wide, config.transfer)),
                pts(i, config.frame_rate),
            )
            .unwrap();
    }
    video.finish().unwrap();
    let pictures = decoded(&path, w, h);
    assert_eq!(pictures.len(), frames as usize);
    for (i, p) in pictures.iter().enumerate() {
        assert_eq!(stamp(p, w), i as u32, "picture {i}");
    }
    Some(path)
}

#[test]
fn an_h264_file_holds_every_picture_in_order_with_its_keyframes() {
    let config = EncoderConfig::new(640, 360, 30.0).keyframe_interval(30);
    let Some(path) = file_round_trip("h264.mp4", config, 75) else {
        return;
    };
    let info = probe(
        &path,
        "stream=codec_name,width,height,pix_fmt,nb_frames,r_frame_rate",
    );
    for want in [
        "codec_name=h264",
        "width=640",
        "height=360",
        "pix_fmt=yuv420p",
        "nb_frames=75",
        "r_frame_rate=30/1",
    ] {
        assert!(info.contains(want), "{want} in\n{info}");
    }
    let duration = probe(&path, "format=duration");
    let secs: f64 = duration
        .trim()
        .trim_start_matches("duration=")
        .parse()
        .unwrap();
    assert!((secs - 2.5).abs() < 0.05, "{secs}");
    assert_eq!(keyframes(&path), [0, 30, 60]);
}

#[test]
fn hdr_is_coded_as_ten_bit_hevc_tagged_pq() {
    let config = EncoderConfig::new(640, 360, 25.0)
        .codec(Codec::Hevc)
        .transfer(Transfer::Pq);
    let Some(path) = file_round_trip("hevc-pq.mp4", config, 20) else {
        return;
    };
    let info = probe(
        &path,
        "stream=codec_name,codec_tag_string,pix_fmt,color_transfer,color_primaries,color_space",
    );
    for want in [
        "codec_name=hevc",
        "codec_tag_string=hvc1",
        "pix_fmt=yuv420p10le",
        "color_transfer=smpte2084",
        "color_primaries=bt2020",
        "color_space=bt2020nc",
    ] {
        assert!(info.contains(want), "{want} in\n{info}");
    }
}

#[test]
fn eight_bit_hevc_and_bgra_rows_code_too() {
    if !tool("ffmpeg") {
        return;
    }
    let (w, h) = (320usize, 240usize);
    let config = EncoderConfig::new(w as u32, h as u32, 30.0).codec(Codec::Hevc);
    let path = scratch("hevc-bgra.mp4");
    let Some(mut video) = open(VideoEncoder::create(&path, config)) else {
        return;
    };
    for i in 0..10u32 {
        // Gray rows: B = G = R, so the luma is the value again.
        let (y, _) = planes(i, w, h, false);
        let bgra: Vec<u8> = y
            .iter()
            .flat_map(|&v| {
                let full = ((f32::from(v) - 16.0) * 255.0 / 219.0).clamp(0.0, 255.0) as u8;
                [full, full, full, 255]
            })
            .collect();
        video
            .push(
                Picture::Bgra {
                    data: &bgra,
                    stride: w * 4,
                },
                pts(i, 30.0),
            )
            .unwrap();
    }
    video.finish().unwrap();
    assert!(probe(&path, "stream=codec_name").contains("hevc"));
    let pictures = decoded(&path, w, h);
    assert_eq!(pictures.len(), 10);
    for (i, p) in pictures.iter().enumerate() {
        assert_eq!(stamp(p, w), i as u32, "picture {i}");
    }
}

#[test]
fn a_stream_is_an_annex_b_sequence_a_decoder_joins_at_any_keyframe() {
    if !tool("ffmpeg") {
        return;
    }
    let (w, h) = (640usize, 360usize);
    let config = EncoderConfig::new(w as u32, h as u32, 60.0)
        .keyframe_interval(600)
        .realtime(true);
    let Some(mut stream) = open(StreamEncoder::new(config)) else {
        return;
    };
    let mut packets = Vec::new();
    for i in 0..40u32 {
        let (y, uv) = planes(i, w, h, false);
        let picture = Picture::Nv12(nv12(&y, &uv, w, h, false, Transfer::Sdr));
        if i == 25 {
            stream.push_keyframe(picture, pts(i, 60.0)).unwrap();
        } else {
            stream.push(picture, pts(i, 60.0)).unwrap();
        }
        while let Some(p) = stream.next_packet().unwrap() {
            packets.push(p);
        }
    }
    assert!(
        stream
            .push(
                Picture::Nv12(nv12(&[], &[], w, h, false, Transfer::Sdr)),
                pts(50, 60.0)
            )
            .is_err()
    );
    stream.flush().unwrap();
    while let Some(p) = stream.next_packet().unwrap() {
        packets.push(p);
    }
    assert_eq!(packets.len(), 40);
    for (i, p) in packets.iter().enumerate() {
        assert_eq!(p.pts, pts(i as u32, 60.0), "packet {i}");
        assert_eq!(p.keyframe, i == 0 || i == 25, "packet {i}");
    }
    let sets = stream
        .parameter_sets()
        .expect("the stream's parameter sets");
    // The whole stream, and the stream joined at the forced keyframe.
    for (from, name) in [(0usize, "all.h264"), (25, "joined.h264")] {
        let bytes: Vec<u8> = packets[from..]
            .iter()
            .flat_map(|p| p.annex_b(&sets))
            .collect();
        let path = scratch(name);
        std::fs::write(&path, bytes).unwrap();
        let pictures = decoded(&path, w, h);
        assert_eq!(pictures.len(), 40 - from, "{name}");
        for (k, p) in pictures.iter().enumerate() {
            assert_eq!(stamp(p, w), (from + k) as u32, "{name} picture {k}");
        }
    }
}

#[test]
fn a_bad_config_or_picture_is_refused() {
    assert!(StreamEncoder::new(EncoderConfig::new(641, 360, 30.0)).is_err());
    assert!(matches!(
        StreamEncoder::new(EncoderConfig::new(640, 360, 30.0).codec(Codec::Vp9)),
        Err(VideoError::Unsupported)
    ));
    assert!(
        StreamEncoder::new(EncoderConfig::new(640, 360, 30.0).transfer(Transfer::Hlg)).is_err()
    );
}

/// Picture `n` of a drifting gradient under grain, as a camera sees a
/// scene: detail enough that a coder spends what it is given.
fn grainy(n: u32, w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64 ^ u64::from(n).wrapping_mul(0x2545_f491_4f6c_dd1d);
    let mut grain = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed % GRAIN) as i32 - GRAIN as i32 / 2
    };
    let mut y = vec![0u8; w * h];
    for r in 0..h {
        for c in 0..w {
            let base = 40 + ((c + r / 2 + n as usize * 3) % 160) as i32;
            y[r * w + c] = (base + grain()).clamp(16, 235) as u8;
        }
    }
    let uv = (0..w * h / 2)
        .map(|i| (128 + (i % 64) as i32 - 32 + grain() / 2).clamp(16, 240) as u8)
        .collect();
    (y, uv)
}

const GRAIN: u64 = 24;

/// Sixty pictures at each rate in turn, the first the encoder is made at,
/// pushed at a realtime sender's pace, coded live or as well as the time
/// allows; `None` without an encoder.
fn coded_at_rates(codec: Codec, rates: &[u32], realtime: bool) -> Option<Vec<Packet>> {
    let (w, h) = (640usize, 480usize);
    let pictures: Vec<(Vec<u8>, Vec<u8>)> = (0..16).map(|n| grainy(n, w, h)).collect();
    let config = EncoderConfig::new(w as u32, h as u32, 30.0)
        .codec(codec)
        .bitrate(rates[0])
        .keyframe_interval(1000)
        .realtime(realtime);
    let mut stream = open(StreamEncoder::new(config))?;
    let mut packets = Vec::new();
    for (k, &bps) in rates.iter().enumerate() {
        stream.set_bitrate(bps).unwrap();
        assert_eq!(stream.config().bitrate, bps);
        for j in 0..60 {
            let i = k as u32 * 60 + j;
            let (y, uv) = &pictures[i as usize % pictures.len()];
            let picture = Picture::Nv12(nv12(y, uv, w, h, false, Transfer::Sdr));
            stream.push(picture, pts(i, 30.0)).unwrap();
            if let Some(p) = stream.wait_packet(Duration::from_millis(50)).unwrap() {
                packets.push(p);
            }
        }
    }
    stream.flush().unwrap();
    while let Some(p) = stream.next_packet().unwrap() {
        packets.push(p);
    }
    Some(packets)
}

/// The mean bytes a picture over the last thirty of the `k`th sixty (the
/// first thirty are the coder settling); a picture the coder dropped counts
/// as none.
fn bytes_a_picture(packets: &[Packet], k: u32) -> f64 {
    let (from, to) = (pts(k * 60 + 30, 30.0), pts(k * 60 + 60, 30.0));
    let bytes: usize = packets
        .iter()
        .filter(|p| p.pts >= from && p.pts < to)
        .map(|p| p.data.len())
        .sum();
    bytes as f64 / 30.0
}

/// Whether `codec` is coded here by GStreamer's x265, which takes a new
/// bitrate only in a new stream.
fn retunes_in_a_new_stream(codec: Codec) -> bool {
    cfg!(target_os = "linux")
        && codec == Codec::Hevc
        && viso_video::support(codec).encode == Some(viso_video::Engine::Software)
}

#[test]
fn the_bitrate_set_mid_stream_is_the_one_the_packets_follow() {
    for codec in [Codec::H264, Codec::Hevc] {
        let Some(packets) = coded_at_rates(codec, &[2_000_000, 300_000, 2_000_000], true) else {
            return;
        };
        let keys: Vec<_> = packets
            .iter()
            .filter(|p| p.keyframe)
            .map(|p| p.pts)
            .collect();
        if retunes_in_a_new_stream(codec) {
            // A new stream at each change, every picture coded once, live
            // or with pictures held back for a better coding.
            let changes = [Duration::ZERO, pts(60, 30.0), pts(120, 30.0)];
            assert_eq!(keys, changes, "{codec:?}");
            let pushed: Vec<_> = (0..180).map(|i| pts(i, 30.0)).collect();
            let times = |packets: &[Packet]| packets.iter().map(|p| p.pts).collect::<Vec<_>>();
            assert_eq!(times(&packets), pushed, "{codec:?}");
            let held = coded_at_rates(codec, &[2_000_000, 300_000, 2_000_000], false).unwrap();
            assert_eq!(times(&held), pushed, "{codec:?}");
        } else {
            // Nothing restarts: no keyframe but the stream's first.
            assert_eq!(keys, [Duration::ZERO], "{codec:?}");
        }
        let (high, low, again) = (
            bytes_a_picture(&packets, 0),
            bytes_a_picture(&packets, 1),
            bytes_a_picture(&packets, 2),
        );
        // What the encoder codes when made at the low rate: a software
        // encoder's quantizer floor can keep that above the budget.
        let made_low = coded_at_rates(codec, &[300_000], true).unwrap();
        let made_low = bytes_a_picture(&made_low, 0);
        let budget = |bps: f64| bps / 8.0 / 30.0;
        eprintln!(
            "{codec:?}: {} packets of 180; {high:.0} bytes a picture at 2 Mbit/s, {low:.0} at \
             300 kbit/s, {again:.0} at 2 Mbit/s again, {made_low:.0} made at 300 kbit/s \
             (budgets {:.0} and {:.0})",
            packets.len(),
            budget(2e6),
            budget(3e5)
        );
        assert!(
            low < 1.5 * made_low.max(budget(3e5)),
            "{codec:?}: {low:.0} bytes at 300 kbit/s, {made_low:.0} made at it"
        );
        // VideoToolbox keeps to the low budget itself.
        if cfg!(target_vendor = "apple") {
            assert!(
                low < 1.5 * budget(3e5),
                "{codec:?}: {low:.0} bytes at 300 kbit/s"
            );
        }
        assert!(
            high > 2.0 * low && again > 2.0 * low,
            "{codec:?}: {high:.0}, {low:.0}, {again:.0}"
        );
        assert!(
            high < 1.5 * budget(2e6) && again < 1.5 * budget(2e6),
            "{codec:?}: {high:.0}, {again:.0}"
        );
    }
}

#[test]
fn a_rate_of_nothing_is_refused_and_one_set_is_kept() {
    let Some(mut stream) = open(StreamEncoder::new(EncoderConfig::new(320, 192, 30.0))) else {
        return;
    };
    assert!(stream.set_bitrate(0).is_err());
    for bad in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert!(stream.set_frame_rate(bad).is_err(), "{bad}");
    }
    assert_eq!(stream.config().frame_rate, 30.0);
    stream.set_frame_rate(12.5).unwrap();
    stream.set_bitrate(250_000).unwrap();
    assert_eq!(
        (stream.config().frame_rate, stream.config().bitrate),
        (12.5, 250_000)
    );
    // Set before the first picture, then coded at.
    let (y, uv) = planes(0, 320, 192, false);
    stream
        .push(
            Picture::Nv12(nv12(&y, &uv, 320, 192, false, Transfer::Sdr)),
            Duration::ZERO,
        )
        .unwrap();
    stream.set_frame_rate(30.0).unwrap();
    stream.flush().unwrap();
    assert!(stream.next_packet().unwrap().is_some());
}

#[test]
fn the_h264_profile_asked_for_is_the_one_coded() {
    let (w, h) = (320usize, 192usize);
    for realtime in [false, true] {
        for (profile, idc, constrained) in [
            (H264Profile::ConstrainedBaseline, 66, true),
            (H264Profile::Main, 77, false),
            (H264Profile::High, 100, false),
        ] {
            let config = EncoderConfig::new(w as u32, h as u32, 30.0)
                .profile(profile)
                .realtime(realtime);
            let Some(mut stream) = open(StreamEncoder::new(config)) else {
                return;
            };
            for i in 0..3 {
                let (y, uv) = planes(i, w, h, false);
                stream
                    .push(
                        Picture::Nv12(nv12(&y, &uv, w, h, false, Transfer::Sdr)),
                        pts(i, 30.0),
                    )
                    .unwrap();
            }
            stream.flush().unwrap();
            let sets = stream
                .parameter_sets()
                .expect("the stream's parameter sets");
            // profile_idc, then the constraint flags: set 1 says a
            // Baseline stream keeps to the constrained tools. VideoToolbox
            // codes each profile; an encoder elsewhere may code a lower one
            // than asked (Android's software encoder codes up to Main), and
            // one without Constrained Baseline codes Baseline.
            let (got, flags) = (sets.sps[1], sets.sps[2]);
            if cfg!(target_vendor = "apple") {
                assert_eq!(got, idc, "{profile:?} realtime={realtime}");
            } else {
                assert!(
                    [66, 77, 100].contains(&got) && got <= idc,
                    "{profile:?} realtime={realtime}: {got}"
                );
            }
            if constrained && cfg!(target_vendor = "apple") {
                assert_ne!(
                    flags & 0x40,
                    0,
                    "{profile:?} realtime={realtime}: {flags:#x}"
                );
            }
        }
    }
}

/// Pictures a second coded at 1080p, file and stream: run with
/// `--ignored --nocapture`.
#[test]
#[ignore]
fn throughput_at_1080p() {
    let (w, h) = (1920usize, 1080usize);
    let frames = 240u32;
    let pictures: Vec<(Vec<u8>, Vec<u8>)> = (0..8).map(|i| planes(i, w, h, false)).collect();
    for (codec, realtime) in [
        (Codec::H264, false),
        (Codec::H264, true),
        (Codec::Hevc, false),
        (Codec::Hevc, true),
    ] {
        let config = EncoderConfig::new(w as u32, h as u32, 60.0)
            .codec(codec)
            .realtime(realtime);
        let Some(mut stream) = open(StreamEncoder::new(config)) else {
            return;
        };
        let mut bytes = 0usize;
        let mut latency = Duration::ZERO;
        let start = Instant::now();
        for i in 0..frames {
            let (y, uv) = &pictures[i as usize % pictures.len()];
            let pushed = Instant::now();
            stream
                .push(
                    Picture::Nv12(nv12(y, uv, w, h, false, Transfer::Sdr)),
                    pts(i, 60.0),
                )
                .unwrap();
            if realtime {
                // One picture at a time, as a live stream sends them.
                let p = stream
                    .wait_packet(Duration::from_secs(2))
                    .unwrap()
                    .expect("a realtime encoder hands each picture straight out");
                latency += pushed.elapsed();
                bytes += p.data.len();
            }
            while let Some(p) = stream.next_packet().unwrap() {
                bytes += p.data.len();
            }
        }
        stream.flush().unwrap();
        while let Some(p) = stream.next_packet().unwrap() {
            bytes += p.data.len();
        }
        let secs = start.elapsed().as_secs_f64();
        eprintln!(
            "{codec:?} realtime={realtime}: {:.0} fps, {:.2} Mbit/s at 60 fps{}",
            f64::from(frames) / secs,
            bytes as f64 * 8.0 / (f64::from(frames) / 60.0) / 1e6,
            if realtime {
                format!(
                    ", {:.2} ms a picture pushed to packet",
                    latency.as_secs_f64() * 1e3 / f64::from(frames)
                )
            } else {
                String::new()
            }
        );
    }
}

/// Files this crate writes, read back by its own decoder: every picture, its
/// time and its index, and a seek that lands on the very frame.
#[test]
fn its_own_files_decode_frame_exactly() {
    use viso_video::{Seek, VideoDecoder, mock};
    let (w, h, frames) = (320u32, 192u32, 48u32);
    for config in [
        EncoderConfig::new(w, h, 24.0).keyframe_interval(12),
        EncoderConfig::new(w, h, 24.0)
            .keyframe_interval(12)
            .codec(Codec::Hevc)
            .transfer(Transfer::Pq),
    ] {
        let wide = config.depth() == 10;
        let path = scratch(&format!("own-{:?}-{}.mp4", config.codec, config.depth()));
        let Some(mut video) = open(VideoEncoder::create(&path, config)) else {
            return;
        };
        let (mut y, mut uv) = (Vec::new(), Vec::new());
        for i in 0..frames {
            mock::planes(i, w, h, wide, &mut y, &mut uv);
            let picture = mock::picture(w, h, wide, config.transfer, &y, &uv);
            match video.push(Picture::Nv12(picture), pts(i, 24.0)) {
                // An encoder that opens at this depth but cannot code it.
                Err(VideoError::Unsupported) => return,
                other => other.unwrap(),
            }
        }
        match video.finish() {
            Err(VideoError::Unsupported) => return,
            other => other.unwrap(),
        }
        let mut decoder = match VideoDecoder::open(&path) {
            Err(VideoError::Unsupported) => return,
            other => other.unwrap(),
        };
        let info = *decoder.info();
        assert_eq!((info.width, info.height), (w, h));
        assert_eq!(info.codec, config.codec);
        assert_eq!(info.transfer, config.transfer);
        assert_eq!(info.bit_depth, config.depth());
        assert_eq!(info.frames, Some(u64::from(frames)));
        let mut n = 0;
        while let Some(frame) = decoder.next_frame().unwrap() {
            assert_eq!(
                mock::counter(&frame.picture),
                Some(n),
                "{:?} frame {n}",
                config.codec
            );
            let drift = frame.pts.abs_diff(pts(n, 24.0));
            assert!(
                drift < Duration::from_millis(1),
                "frame {n} at {:?}",
                frame.pts
            );
            n += 1;
        }
        assert_eq!(n, frames);
        for at in [37u32, 5, 47, 12] {
            decoder.seek(Seek::Frame(u64::from(at))).unwrap();
            let frame = decoder.next_frame().unwrap().expect("a frame");
            assert_eq!(mock::counter(&frame.picture), Some(at), "seek to {at}");
        }
    }
}
