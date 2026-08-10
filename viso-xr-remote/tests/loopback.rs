//! A headset and a desktop on this machine, over the loopback: tracking
//! goes out, frames drawn for it (each stamped with its tracking's number)
//! come back decoded with the views they were drawn at, a link slower than
//! the frames skips rather than queues, and the time from tracking to
//! frame is measured.
//!
//! Where the platform has no encoder or decoder, a test says so and passes.

use std::thread;
use std::time::{Duration, Instant};

use viso_math::{Quat, Vec3};
use viso_video::{Picture, Transfer, VideoError, mock};
use viso_xr::{Fov, Pose};
use viso_xr_remote::{
    Hello, HostOptions, HostSession, RemoteClient, RemoteError, RemoteHost, Sent, Tracking, View,
    eye_cameras,
};

fn hello(eye: [u32; 2], refresh: f32) -> Hello {
    Hello {
        eye_size: eye,
        refresh,
        hevc: true,
        hdr: false,
    }
}

/// The tracking of frame `seq`: the head turning a little each frame.
fn tracking(seq: u32) -> Tracking {
    let turn = Quat::from_axis_angle(Vec3::new(0.0, 1.0, 0.0), seq as f32 * 0.01);
    let fov = Fov {
        left: -0.8,
        right: 0.7,
        down: -0.75,
        up: 0.8,
    };
    let eye = |x: f32| View {
        pose: Pose {
            position: Vec3::new(x, 1.6, 0.0),
            orientation: turn,
        },
        fov,
    };
    Tracking {
        seq,
        time: i64::from(seq) * 11_111_111,
        head: Pose {
            position: Vec3::new(0.0, 1.6, 0.0),
            orientation: turn,
        },
        views: [eye(-0.032), eye(0.032)],
        ..Tracking::default()
    }
}

/// `None` (said) where the platform cannot code the stream.
fn unsupported<T>(r: Result<T, RemoteError>) -> Option<T> {
    match r {
        Err(RemoteError::Video(VideoError::Unsupported)) => {
            eprintln!("no encoder or decoder here; skipped");
            None
        }
        other => Some(other.unwrap()),
    }
}

/// Draws and sends frames for the tracking the headset sends, each picture
/// stamped with its tracking's number (modulo `cycle`, where the pictures
/// are made once), until the headset leaves.
fn serve(mut session: HostSession, cycle: Option<u32>) -> HostSession {
    let (w, h) = (session.config().width, session.config().height);
    let made: Vec<(Vec<u8>, Vec<u8>)> = (0..cycle.unwrap_or(0))
        .map(|n| {
            let (mut y, mut uv) = (Vec::new(), Vec::new());
            mock::planes(n, w, h, false, &mut y, &mut uv);
            (y, uv)
        })
        .collect();
    let (mut y, mut uv) = (Vec::new(), Vec::new());
    let mut seen = None;
    loop {
        let t = match session.wait_tracking(seen, Duration::from_secs(5)) {
            Ok(Some(t)) => t,
            Ok(None) | Err(RemoteError::Closed(_)) => return session,
            Err(e) => panic!("{e}"),
        };
        seen = Some(t.seq);
        // Both eyes' cameras come from the tracking's views.
        let [l, r] = eye_cameras(&t, 0.05);
        assert!((l.eye - t.views[0].pose.position).length() < 1e-6);
        assert!((r.eye - t.views[1].pose.position).length() < 1e-6);
        let picture = match cycle {
            Some(n) => {
                let (y, uv) = &made[(t.seq % n) as usize];
                mock::picture(w, h, false, Transfer::Sdr, y, uv)
            }
            None => {
                mock::planes(t.seq, w, h, false, &mut y, &mut uv);
                mock::picture(w, h, false, Transfer::Sdr, &y, &uv)
            }
        };
        match session.send(Picture::Nv12(picture), &t) {
            Ok(_) => {}
            Err(RemoteError::Closed(_)) => return session,
            Err(e) => panic!("{e}"),
        }
    }
}

#[test]
fn frames_come_back_for_the_tracking_they_were_drawn_for() {
    let host = RemoteHost::bind("127.0.0.1:0").unwrap();
    let addr = host.local_addr().unwrap();
    let desk = thread::spawn(move || {
        unsupported(host.accept(HostOptions::default())).map(|s| serve(s, None))
    });
    let mut client = RemoteClient::connect(addr, hello([320, 192], 60.0)).unwrap();
    let mut shown = 0;
    for seq in 0..60u32 {
        let t = tracking(seq);
        if client.send_tracking(&t).is_err() {
            break;
        }
        let frame = match client.poll(Duration::from_secs(2)) {
            Ok(Some(f)) => f,
            Ok(None) => panic!("no frame for tracking {seq}"),
            Err(RemoteError::Closed(_)) => break,
            Err(e) => panic!("{e}"),
        };
        assert_eq!(frame.seq, seq);
        assert_eq!(frame.time, t.time);
        assert_eq!(frame.views, t.views);
        assert_eq!((frame.picture.width, frame.picture.height), (640, 192));
        assert_eq!(mock::counter(&frame.picture), Some(seq));
        assert!(frame.latency.is_some());
        shown += 1;
    }
    let stats = client.stats();
    drop(client);
    let Some(session) = desk.join().unwrap() else {
        return;
    };
    assert_eq!(shown, 60);
    assert_eq!(stats.shown, 60);
    assert_eq!(session.stats().coded, 60);
    assert_eq!(session.stats().skipped, 0);
    eprintln!(
        "320×192 a eye: {:.2} ms from tracking to frame",
        stats.mean_latency_ms
    );
}

#[test]
fn a_slow_link_skips_frames_and_the_headset_still_decodes_the_newest() {
    let host = RemoteHost::bind("127.0.0.1:0").unwrap();
    let addr = host.local_addr().unwrap();
    let desk = thread::spawn(move || {
        // A bitrate the loopback's buffers cannot hold a few seconds of.
        let options = HostOptions {
            bitrate: Some(50_000_000),
            ..HostOptions::default()
        };
        let mut session = unsupported(host.accept(options))?;
        let t = session
            .wait_tracking(None, Duration::from_secs(5))
            .unwrap()
            .unwrap();
        let (w, h) = (session.config().width, session.config().height);
        let (mut y, mut uv) = (Vec::new(), Vec::new());
        // Far more than the headset takes while it is not reading.
        let mut last = 0;
        for n in 0..240u32 {
            mock::planes(n, w, h, false, &mut y, &mut uv);
            // Noise below the stamp, which no coder makes small.
            let mut seed = 0x9e37_79b9_u32 ^ n.wrapping_mul(0x85eb_ca6b);
            for v in &mut y[w as usize * 64..] {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                *v = 16 + (seed % 220) as u8;
            }
            let picture = mock::picture(w, h, false, Transfer::Sdr, &y, &uv);
            let t = Tracking { seq: n, ..t };
            if let Sent::Coded(_) = session.send(Picture::Nv12(picture), &t).unwrap() {
                last = n;
            }
        }
        Some((session, last))
    });
    let mut client = RemoteClient::connect(addr, hello([960, 1080], 90.0)).unwrap();
    client.send_tracking(&tracking(0)).unwrap();
    let Some((session, last)) = desk.join().unwrap() else {
        return;
    };
    let stats = session.stats();
    assert!(stats.skipped > 0, "{stats:?}");
    assert_eq!(stats.coded + stats.skipped, 240);
    // Everything coded decodes, the newest last.
    let mut newest = None;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        match client.poll(Duration::from_millis(200)).unwrap() {
            Some(f) => newest = Some(f.seq),
            None if newest == Some(last) => break,
            None => {}
        }
    }
    assert_eq!(newest, Some(last), "{:?}", client.stats());
    assert_eq!(client.stats().keyframes_asked, 0);
    drop(session);
}

/// A headset's stream at its own size and rate, the desktop drawing for
/// each tracking as it comes: run with `--ignored --nocapture`.
#[test]
#[ignore]
fn throughput_and_latency_at_a_headsets_size() {
    for (eye, refresh) in [
        ([1832u32, 1920u32], 90.0f32),
        ([1440, 1584], 72.0),
        ([960, 1080], 72.0),
    ] {
        let host = RemoteHost::bind("127.0.0.1:0").unwrap();
        let addr = host.local_addr().unwrap();
        let desk = thread::spawn(move || {
            unsupported(host.accept(HostOptions::default())).map(|s| serve(s, Some(8)))
        });
        let mut client = RemoteClient::connect(addr, hello(eye, refresh)).unwrap();
        let period = Duration::from_secs_f32(1.0 / refresh);
        let frames = (refresh * 3.0) as u32;
        let start = Instant::now();
        let mut shown = 0;
        for seq in 0..frames {
            let due = start + period * seq;
            if let Some(wait) = due.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            if client.send_tracking(&tracking(seq)).is_err() {
                break;
            }
            if let Ok(Some(f)) = client.poll(period) {
                assert_eq!(mock::counter(&f.picture), Some(f.seq % 8));
                shown += 1;
            }
        }
        let took = start.elapsed().as_secs_f64();
        let stats = client.stats();
        drop(client);
        let Some(session) = desk.join().unwrap() else {
            continue;
        };
        let host_stats = session.stats();
        eprintln!(
            "{}×{} a eye at {refresh} Hz, {:?}: {shown}/{frames} shown, {:.1} ms tracking to frame, \
             {:.1} Mbit/s, {} skipped",
            eye[0],
            eye[1],
            session.config().codec,
            stats.mean_latency_ms,
            host_stats.bytes as f64 * 8.0 / took / 1e6,
            host_stats.skipped
        );
    }
}
