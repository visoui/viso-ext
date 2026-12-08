//! A stream coded by the platform's encoder and decoded packet by packet by
//! its decoder, as a live receiver takes it: every picture comes back, in
//! order, its index found again, and a receiver can join at a keyframe.
//!
//! Where the platform has no encoder or decoder, a test says so and passes.
//! VP8, decoded in software, is decoded everywhere.

use std::time::{Duration, Instant};

use viso_video::{
    Codec, EncoderConfig, Engine, Packet, ParameterSets, Picture, StreamDecoder, StreamEncoder,
    StreamFormat, Transfer, VideoError, YuvMatrix, mock,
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

/// Codes the mock pictures `indices` names, each shown at its index's time
/// (gaps where pictures were skipped), one packet each, in realtime.
fn coded_at(
    config: EncoderConfig,
    indices: impl IntoIterator<Item = u32>,
) -> Option<(Vec<Packet>, ParameterSets)> {
    let (w, h) = (config.width, config.height);
    let wide = config.depth() == 10;
    let mut stream = encoder(config)?;
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    let mut packets = Vec::new();
    for i in indices {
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
    let sets = stream
        .parameter_sets()
        .expect("the stream's parameter sets");
    Some((packets, sets))
}

/// A picture decoded: the index it carries, its time and its size.
type Seen = (Option<u32>, Duration, (u32, u32));

/// Every picture `d` hands out, waiting up to a second for more while
/// fewer than `want` are out.
fn take_frames(d: &mut StreamDecoder, seen: &mut Vec<Seen>, want: usize) {
    let deadline = Instant::now() + Duration::from_secs(1);
    loop {
        let wait = if seen.len() >= want {
            Duration::ZERO
        } else {
            deadline.saturating_duration_since(Instant::now())
        };
        match d.wait_frame(wait) {
            Ok(Some(f)) => seen.push((
                mock::counter(&f.picture),
                f.pts,
                (f.picture.width, f.picture.height),
            )),
            Ok(None) | Err(_) => return,
        }
    }
}

#[test]
fn an_annex_b_stream_with_its_sets_in_band_decodes_through_its_own_format() {
    // Pictures skipped as a sender under congestion skips them: every
    // third, then a run.
    let indices: Vec<u32> = (0..40)
        .filter(|i| i % 3 != 2 && !(20..26).contains(i))
        .collect();
    for config in [
        EncoderConfig::new(320, 180, 30.0),
        EncoderConfig::new(320, 180, 30.0).codec(Codec::Hevc),
        EncoderConfig::new(320, 180, 30.0)
            .codec(Codec::Hevc)
            .transfer(Transfer::Pq),
    ] {
        // 180 rows code as 192 (H.264) or a multiple of HEVC's block,
        // cropped back.
        let config = config
            .keyframe_interval(10)
            .realtime(true)
            .bitrate(2_000_000);
        let Some((packets, sets)) = coded_at(config, indices.iter().copied()) else {
            continue;
        };
        assert_eq!(packets.len(), indices.len());
        // What crosses the network: access units in Annex B, keyframes led
        // by their parameter sets.
        let units: Vec<(Vec<u8>, Duration, bool)> = packets
            .iter()
            .map(|p| (p.annex_b(&sets), p.pts, p.keyframe))
            .collect();
        let codec = config.codec;
        let mut d: Option<StreamDecoder> = None;
        let mut seen = Vec::new();
        for (au, at, key) in &units {
            if d.is_none() {
                let sets = ParameterSets::from_annex_b(codec, au).expect("a keyframe's sets");
                let format = StreamFormat::from_parameter_sets(codec, sets).unwrap();
                assert_eq!(
                    (format.width, format.height, format.transfer),
                    (320, 180, config.transfer),
                    "{codec:?}"
                );
                let Some(made) = decoder(format) else {
                    return;
                };
                d = Some(made);
            }
            let d = d.as_mut().unwrap();
            let packet = Packet::from_annex_b(codec, au, *at);
            assert_eq!(packet.keyframe, *key);
            d.push(&packet).unwrap();
            take_frames(d, &mut seen, 0);
        }
        let d = d.as_mut().unwrap();
        take_frames(d, &mut seen, units.len());
        let want: Vec<_> = indices.iter().map(|&i| (Some(i), pts(i, 30.0))).collect();
        let near = seen.len() == want.len()
            && seen.iter().zip(&want).all(|(a, b)| {
                a.0 == b.0 && a.1.abs_diff(b.1) < Duration::from_millis(1) && a.2 == (320, 180)
            });
        assert!(near, "{codec:?}: {seen:?}");
    }
}

#[test]
fn a_lost_picture_fails_at_most_until_the_next_keyframe() {
    for codec in [Codec::H264, Codec::Hevc] {
        let config = EncoderConfig::new(320, 192, 30.0)
            .codec(codec)
            .keyframe_interval(10)
            .realtime(true)
            .bitrate(2_000_000);
        let Some((packets, sets)) = coded_at(config, 0..30) else {
            continue;
        };
        assert!(packets[10].keyframe && packets[20].keyframe);
        let format = StreamFormat::from_parameter_sets(codec, sets).unwrap();
        let Some(mut d) = decoder(format) else {
            return;
        };
        let mut seen = Vec::new();
        let mut refused = 0;
        for (i, p) in packets.iter().enumerate() {
            // The fourth picture is lost on the way, and the eighth arrives
            // as garbage.
            if i == 4 {
                continue;
            }
            let p = if i == 8 {
                Packet {
                    data: vec![0, 0, 0, 3, 0x41, 0xff, 0x13],
                    ..p.clone()
                }
            } else {
                p.clone()
            };
            if d.push(&p).is_err() {
                refused += 1;
            }
            take_frames(&mut d, &mut seen, 0);
        }
        // Until the last picture is out: the pictures broken by the loss
        // may come out too, unreadable, so their count says nothing.
        let deadline = Instant::now() + Duration::from_secs(2);
        while !seen.iter().any(|f| f.0 == Some(29)) && Instant::now() < deadline {
            let want = seen.len() + 1;
            take_frames(&mut d, &mut seen, want);
        }
        let shown: Vec<u32> = seen.iter().filter_map(|f| f.0).collect();
        // Every picture before the loss and from the next keyframe on is
        // there, whole; between, the decoder may refuse or show what it
        // can.
        for n in (0..4).chain(10..30) {
            assert!(
                shown.contains(&n),
                "{codec:?}: picture {n} in {seen:?}, {refused} refused"
            );
        }
        let after: Vec<u32> = shown.iter().copied().filter(|&n| n >= 10).collect();
        assert_eq!(after, (10..30).collect::<Vec<_>>(), "{codec:?}");
    }
}

#[test]
fn new_parameter_sets_in_band_start_the_decoder_over_on_them() {
    // A sender that changes its size: a new stream, new sets at its first
    // keyframe.
    let small = EncoderConfig::new(320, 192, 30.0).realtime(true);
    let large = EncoderConfig::new(640, 360, 30.0).realtime(true);
    let Some((first, first_sets)) = coded_at(small.bitrate(2_000_000), 0..10) else {
        return;
    };
    let Some((second, second_sets)) = coded_at(large.bitrate(4_000_000), 10..20) else {
        return;
    };
    assert_ne!(first_sets, second_sets);
    let format = StreamFormat::from_parameter_sets(Codec::H264, first_sets.clone()).unwrap();
    let Some(mut d) = decoder(format) else {
        return;
    };
    let mut seen = Vec::new();
    for (packets, sets, size) in [
        (&first, &first_sets, (320, 192)),
        (&second, &second_sets, (640, 360)),
    ] {
        for p in packets {
            let au = p.annex_b(sets);
            d.push(&Packet::from_annex_b(Codec::H264, &au, p.pts))
                .unwrap();
            // Each picture taken before the next packet: one left in the
            // old decoder would go with it.
            let had = seen.len();
            take_frames(&mut d, &mut seen, had + 1);
        }
        assert_eq!((d.format().width, d.format().height), size);
    }
    let want: Vec<Seen> = (0..20)
        .map(|i| {
            (
                Some(i),
                pts(i, 30.0),
                if i < 10 { (320, 192) } else { (640, 360) },
            )
        })
        .collect();
    let times_near = seen.len() == want.len()
        && seen
            .iter()
            .zip(&want)
            .all(|(a, b)| a.0 == b.0 && a.2 == b.2 && a.1.abs_diff(b.1) < Duration::from_millis(1));
    assert!(times_near, "{seen:?}");
    assert_eq!(d.format().sets, second_sets);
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

/// The temporal units of an AV1 stream in OBUs, as `ffmpeg -f obu` writes
/// one: each begins at a temporal delimiter.
fn temporal_units(data: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at < data.len() {
        let header = data[at];
        let head = if header & 0x04 != 0 { 2 } else { 1 };
        let (mut size, mut n, mut shift) = (0usize, 0, 0);
        while data[at + head + n] & 0x80 != 0 {
            size |= usize::from(data[at + head + n] & 0x7f) << shift;
            shift += 7;
            n += 1;
        }
        size |= usize::from(data[at + head + n]) << shift;
        if (header >> 3) & 0x0f == 2 {
            starts.push(at);
        }
        at += head + n + 1 + size;
    }
    starts.push(data.len());
    starts.windows(2).map(|w| &data[w[0]..w[1]]).collect()
}

#[test]
fn an_av1_stream_decodes_where_the_platform_does() {
    if viso_video::support(Codec::Av1).decode.is_none() {
        eprintln!("no AV1 decoder here; skipped");
        return;
    }
    // Twelve 192×108 pictures of SVT-AV1, a key frame each six.
    let data = include_bytes!("data/testsrc-192x108.obu");
    let units = temporal_units(data);
    assert_eq!(units.len(), 12);
    let packets: Vec<Packet> = units
        .iter()
        .enumerate()
        .map(|(i, u)| Packet::from_obus(u, pts(i as u32, 30.0)))
        .collect();
    let keys: Vec<usize> = (0..12).filter(|&i| packets[i].keyframe).collect();
    assert_eq!(keys, [0, 6]);
    let sets = ParameterSets::from_obus(&packets[0].data).expect("a sequence header");
    let format = StreamFormat::from_parameter_sets(Codec::Av1, sets).unwrap();
    assert_eq!((format.width, format.height), (192, 108));
    let mut decoder = StreamDecoder::new(format).unwrap();
    let mut shown = Vec::new();
    for packet in &packets {
        decoder.push(packet).unwrap();
        while let Some(frame) = decoder.wait_frame(Duration::from_millis(500)).unwrap() {
            let p = frame.picture;
            let lit = p.y[..p.width as usize].iter().any(|&v| v > 100);
            shown.push((frame.pts, p.width, p.height, lit));
            if shown.len() == packets.len() {
                break;
            }
        }
    }
    assert_eq!(shown.len(), 12, "{shown:?}");
    for (i, (pts_shown, w, h, lit)) in shown.iter().enumerate() {
        assert_eq!(*pts_shown, pts(i as u32, 30.0));
        assert_eq!((*w, *h), (192, 108));
        assert!(*lit, "picture {i} is dark");
    }
}

#[test]
fn an_av1_stream_codes_and_decodes_where_the_platform_does() {
    let support = viso_video::support(Codec::Av1);
    if support.encode.is_none() {
        eprintln!("no AV1 encoder here; skipped");
        return;
    }
    let (w, h, frames) = (320u32, 192u32, 30u32);
    let config = EncoderConfig::new(w, h, 30.0)
        .codec(Codec::Av1)
        .keyframe_interval(10)
        .realtime(true)
        .bitrate(2_000_000);
    let mut stream = StreamEncoder::new(config).expect("the encoder support reports");
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    let mut packets = Vec::new();
    for i in 0..frames {
        mock::planes(i, w, h, false, &mut y, &mut uv);
        let picture = Picture::Nv12(mock::picture(w, h, false, Transfer::Sdr, &y, &uv));
        // A keyframe asked for, and the bitrate changed, mid-stream.
        if i == 15 {
            stream.push_keyframe(picture, pts(i, 30.0)).unwrap();
        } else {
            stream.push(picture, pts(i, 30.0)).unwrap();
        }
        if i == 20 {
            stream.set_bitrate(1_500_000).unwrap();
        }
        while let Some(p) = stream.next_packet().unwrap() {
            packets.push(p);
        }
    }
    stream.flush().unwrap();
    while let Some(p) = stream.next_packet().unwrap() {
        packets.push(p);
    }
    assert_eq!(packets.len(), frames as usize);
    let sets = stream
        .parameter_sets()
        .expect("the stream's sequence header");
    assert!(sets.vps.is_none() && sets.pps.is_empty());
    assert!(packets[0].keyframe && packets[15].keyframe);
    for (i, p) in packets.iter().enumerate() {
        // OBUs with their sizes, no temporal delimiter first, each keyframe
        // led by the sequence header.
        assert_eq!(p.data[0] & 0x82, 0x02, "packet {i}");
        assert_ne!((p.data[0] >> 3) & 0x0f, 2, "packet {i}");
        if p.keyframe {
            assert_eq!((p.data[0] >> 3) & 0x0f, 1, "packet {i}");
            assert_eq!(ParameterSets::from_obus(&p.data).as_ref(), Some(&sets));
        }
    }
    let format = StreamFormat::from_parameter_sets(Codec::Av1, sets).unwrap();
    assert_eq!((format.width, format.height), (w, h));
    if support.decode.is_none() {
        eprintln!("no AV1 decoder here; decoding skipped");
        return;
    }
    let mut d = StreamDecoder::new(format).unwrap();
    let mut seen = Vec::new();
    for p in &packets {
        d.push(p).unwrap();
        take_frames(&mut d, &mut seen, 0);
    }
    take_frames(&mut d, &mut seen, packets.len());
    let near = seen.len() == packets.len()
        && seen.iter().enumerate().all(|(i, a)| {
            let i = i as u32;
            a.0 == Some(i) && a.1.abs_diff(pts(i, 30.0)) < Duration::from_millis(1) && a.2 == (w, h)
        });
    assert!(near, "{seen:?}");
}

/// The frames of an IVF file, as `ffmpeg -f ivf` writes one.
fn ivf_frames(data: &[u8]) -> Vec<&[u8]> {
    let mut frames = Vec::new();
    let mut at = usize::from(u16::from_le_bytes([data[6], data[7]]));
    while at + 12 <= data.len() {
        let n = u32::from_le_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]]) as usize;
        frames.push(&data[at + 12..at + 12 + n]);
        at += 12 + n;
    }
    frames
}

/// Twelve 192×108 pictures of libvpx, a keyframe each six, then three at
/// 96×54.
fn vp8_packets() -> Vec<Packet> {
    let big = ivf_frames(include_bytes!("data/testsrc-192x108.ivf"));
    let small = ivf_frames(include_bytes!("data/testsrc-96x54.ivf"));
    big.iter()
        .chain(&small)
        .enumerate()
        .map(|(i, frame)| Packet::from_vp8(frame, pts(i as u32, 30.0)))
        .collect()
}

#[test]
fn a_vp8_stream_decodes_everywhere_and_starts_over_at_a_new_size() {
    assert_eq!(
        viso_video::support(Codec::Vp8).decode,
        Some(Engine::Software)
    );
    let packets = vp8_packets();
    let keys: Vec<usize> = (0..packets.len())
        .filter(|&i| packets[i].keyframe)
        .collect();
    assert_eq!(keys, [0, 6, 12]);
    let sets = ParameterSets::from_vp8(&packets[0].data).expect("a keyframe header");
    assert_eq!(ParameterSets::from_vp8(&packets[1].data), None);
    assert_eq!(
        ParameterSets::from_vp8(&packets[6].data),
        Some(sets.clone())
    );
    let format = StreamFormat::from_parameter_sets(Codec::Vp8, sets).unwrap();
    assert_eq!((format.width, format.height), (192, 108));
    assert_eq!(format.transfer, Transfer::Sdr);
    let mut decoder = StreamDecoder::new(format).unwrap();
    for (i, packet) in packets.iter().enumerate() {
        decoder.push(packet).unwrap();
        let frame = decoder.next_frame().unwrap().expect("a picture each frame");
        let p = frame.picture;
        assert_eq!(frame.pts, packet.pts);
        let size = if i < 12 { (192, 108) } else { (96, 54) };
        assert_eq!((p.width, p.height), size, "picture {i}");
        assert!((p.matrix, p.full_range, p.wide) == (YuvMatrix::Bt601, false, false));
        if i == 0 {
            // Samples of the first picture's colour bars, as libvpx decodes
            // them: luma, then Cb and Cr.
            let at = |x: usize, y: usize| {
                let c = (y / 2) * p.uv_stride + (x / 2) * 2;
                (p.y[y * p.y_stride + x], p.uv[c], p.uv[c + 1])
            };
            assert_eq!(at(20, 20), (16, 128, 128));
            assert_eq!(at(100, 20), (210, 16, 146));
            assert_eq!(at(170, 20), (234, 128, 128));
            assert_eq!(at(60, 90), (152, 49, 45));
        }
        assert!(decoder.next_frame().unwrap().is_none());
    }
    assert_eq!((decoder.format().width, decoder.format().height), (96, 54));
}

#[test]
fn a_vp8_stream_joined_late_waits_for_its_next_keyframe() {
    let packets = vp8_packets();
    let sets = ParameterSets::from_vp8(&packets[0].data).unwrap();
    let format = StreamFormat::from_parameter_sets(Codec::Vp8, sets).unwrap();
    let mut decoder = StreamDecoder::new(format).unwrap();
    // A frame that depends on one never had fails to decode, and the
    // decoder takes nothing more until a keyframe.
    decoder.push(&packets[1]).unwrap();
    assert!(decoder.next_frame().is_err());
    assert!(decoder.push(&packets[2]).is_err());
    for packet in &packets[6..12] {
        decoder.push(packet).unwrap();
        let frame = decoder.next_frame().unwrap().expect("a picture");
        assert_eq!(frame.pts, packet.pts);
    }
}
