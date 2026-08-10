//! A stream coded by the platform's encoder and decoded packet by packet by
//! its decoder, as a live receiver takes it: every picture comes back, in
//! order, its index found again, and a receiver can join at a keyframe.
//!
//! Where the platform has no encoder or decoder, a test says so and passes.

use std::time::{Duration, Instant};

use viso_video::{
    Codec, EncoderConfig, Packet, Picture, StreamDecoder, StreamEncoder, StreamFormat, Transfer,
    VideoError, mock,
};

fn pts(i: u32, rate: f64) -> Duration {
    Duration::from_secs_f64(f64::from(i) / rate)
}

/// The encoder for `config`, or `None` (said) where the platform has none.
fn encoder(config: EncoderConfig) -> Option<StreamEncoder> {
    match StreamEncoder::new(config) {
        Err(VideoError::Unsupported) => {
            eprintln!("no {:?} encoder here; skipped", config.codec);
            None
        }
        other => Some(other.unwrap()),
    }
}

fn decoder(format: StreamFormat) -> Option<StreamDecoder> {
    match StreamDecoder::new(format) {
        Err(VideoError::Unsupported) => {
            eprintln!("no stream decoder here; skipped");
            None
        }
        other => Some(other.unwrap()),
    }
}

/// Codes `frames` mock pictures, one packet each, in realtime.
fn coded(config: EncoderConfig, frames: u32) -> Option<(Vec<Packet>, StreamFormat)> {
    let (w, h) = (config.width, config.height);
    let wide = config.depth() == 10;
    let mut stream = encoder(config)?;
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    let mut packets = Vec::new();
    for i in 0..frames {
        mock::planes(i, w, h, wide, &mut y, &mut uv);
        let picture = mock::picture(w, h, wide, config.transfer, &y, &uv);
        match stream.push(Picture::Nv12(picture), pts(i, config.frame_rate)) {
            Err(VideoError::Unsupported) => return None,
            other => other.unwrap(),
        }
        while let Some(p) = stream.next_packet().unwrap() {
            packets.push(p);
        }
    }
    stream.flush().unwrap();
    while let Some(p) = stream.next_packet().unwrap() {
        packets.push(p);
    }
    let format = StreamFormat {
        codec: config.codec,
        width: w,
        height: h,
        transfer: config.transfer,
        sets: stream
            .parameter_sets()
            .expect("the stream's parameter sets"),
    };
    Some((packets, format))
}

#[test]
fn every_packet_decodes_to_its_picture_in_order() {
    for config in [
        EncoderConfig::new(320, 192, 30.0).keyframe_interval(10),
        EncoderConfig::new(320, 192, 30.0)
            .keyframe_interval(10)
            .codec(Codec::Hevc),
        EncoderConfig::new(320, 192, 30.0)
            .keyframe_interval(10)
            .codec(Codec::Hevc)
            .transfer(Transfer::Pq),
    ] {
        let frames = 30;
        // Enough bits that the stamp survives a realtime software coder.
        let config = config.realtime(true).bitrate(2_000_000);
        let Some((packets, format)) = coded(config, frames) else {
            continue;
        };
        assert_eq!(packets.len(), frames as usize);
        let Some(mut d) = decoder(format.clone()) else {
            return;
        };
        let mut seen = Vec::new();
        for p in &packets {
            d.push(p).unwrap();
            while let Some(f) = d.wait_frame(Duration::from_millis(200)).unwrap() {
                assert_eq!(f.picture.wide, config.depth() == 10);
                assert_eq!((f.picture.width, f.picture.height), (320, 192));
                seen.push((mock::counter(&f.picture), f.pts));
                if seen.len() == packets.len() {
                    break;
                }
            }
        }
        let want: Vec<_> = (0..frames).map(|i| (Some(i), pts(i, 30.0))).collect();
        let near = seen
            .iter()
            .zip(&want)
            .all(|(a, b)| a.0 == b.0 && a.1.abs_diff(b.1) < Duration::from_millis(1));
        assert!(
            near && seen.len() == want.len(),
            "{:?}: {seen:?}",
            config.codec
        );
    }
}

#[test]
fn a_receiver_joins_at_a_keyframe() {
    let config = EncoderConfig::new(320, 192, 30.0)
        .keyframe_interval(10)
        .realtime(true);
    let Some((packets, format)) = coded(config, 30) else {
        return;
    };
    let join = packets
        .iter()
        .enumerate()
        .skip(1)
        .find(|(_, p)| p.keyframe)
        .map(|(i, _)| i)
        .expect("a keyframe after the first");
    let Some(mut d) = decoder(format) else {
        return;
    };
    let mut first = None;
    for p in &packets[join..] {
        d.push(p).unwrap();
        if let Some(f) = d.wait_frame(Duration::from_millis(200)).unwrap() {
            first.get_or_insert(mock::counter(&f.picture));
        }
    }
    assert_eq!(first, Some(Some(join as u32)));
}

/// A 1080p stream coded and decoded a picture at a time, as a remote
/// display sends it: run with `--ignored --nocapture`.
#[test]
#[ignore]
fn round_trip_latency_at_1080p() {
    let (w, h) = (1920u32, 1080u32);
    for codec in [Codec::H264, Codec::Hevc] {
        let config = EncoderConfig::new(w, h, 60.0).codec(codec).realtime(true);
        let Some(mut stream) = encoder(config) else {
            return;
        };
        let pictures: Vec<(Vec<u8>, Vec<u8>)> = (0..8)
            .map(|i| {
                let (mut y, mut uv) = (Vec::new(), Vec::new());
                mock::planes(i, w, h, false, &mut y, &mut uv);
                (y, uv)
            })
            .collect();
        let mut d: Option<StreamDecoder> = None;
        let (mut coding, mut decoding) = (Duration::ZERO, Duration::ZERO);
        let frames = 240;
        let start = Instant::now();
        for i in 0..frames {
            let (y, uv) = &pictures[i as usize % pictures.len()];
            let picture = mock::picture(w, h, false, Transfer::Sdr, y, uv);
            let t0 = Instant::now();
            stream.push(Picture::Nv12(picture), pts(i, 60.0)).unwrap();
            let p = stream
                .wait_packet(Duration::from_secs(2))
                .unwrap()
                .expect("a realtime encoder hands each picture straight out");
            let t1 = Instant::now();
            if d.is_none() {
                let format = StreamFormat {
                    codec,
                    width: w,
                    height: h,
                    transfer: Transfer::Sdr,
                    sets: stream.parameter_sets().unwrap(),
                };
                let Some(made) = decoder(format) else {
                    return;
                };
                d = Some(made);
            }
            let d = d.as_mut().unwrap();
            d.push(&p).unwrap();
            let f = d
                .wait_frame(Duration::from_secs(2))
                .unwrap()
                .expect("a picture a packet");
            assert_eq!(mock::counter(&f.picture), Some(i % 8));
            coding += t1 - t0;
            decoding += t1.elapsed();
        }
        let per = |t: Duration| t.as_secs_f64() * 1e3 / f64::from(frames);
        eprintln!(
            "{codec:?}: {:.0} fps, coding {:.2} ms + decoding {:.2} ms a picture",
            f64::from(frames) / start.elapsed().as_secs_f64(),
            per(coding),
            per(decoding)
        );
    }
}
