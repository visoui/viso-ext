//! A headset session shown frames drawn elsewhere: an OpenXR session on GLES
//! and on Vulkan sends its eyes' tracking over the loopback to a desktop
//! drawing a picture red on the left and blue on the right, and shows what
//! comes back — each eye its own half, handed to the compositor at the
//! views it was drawn for. Where no runtime is the test says so and passes,
//! unless `VISO_XR_REQUIRE` is set; a headless Monado
//! (`XRT_COMPOSITOR_NULL=1`, `SIMULATED_ENABLE=1`) is one to run it against.

#![cfg(any(target_os = "linux", target_os = "android"))]

use std::thread;
use std::time::Duration;

use viso_gpu::{Gles3Backend, TextureId, VulkanBackend};
use viso_video::{Picture, VideoError};
use viso_xr::{SessionState, Xr, XrBackend, XrError, XrOptions};
use viso_xr_remote::{
    Hello, HostOptions, Presenter, RemoteClient, RemoteError, RemoteHost, Tracking, View,
};

fn skipped(e: &XrError) -> bool {
    std::env::var_os("VISO_XR_REQUIRE").is_none()
        && matches!(
            e,
            XrError::Loader(_) | XrError::NoHeadset | XrError::Graphics(_)
        )
}

/// The desktop: for each tracking, a picture red on its left half and blue
/// on its right, until the headset leaves. `false` where it cannot code.
fn desktop(host: RemoteHost) -> bool {
    let mut session = match host.accept(HostOptions::default()) {
        Err(RemoteError::Video(VideoError::Unsupported)) => return false,
        other => other.unwrap(),
    };
    let (w, h) = (
        session.config().width as usize,
        session.config().height as usize,
    );
    let mut bgra = vec![0u8; w * h * 4];
    for (i, px) in bgra.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *px = if i % w < w / 2 {
            [30, 30, 220, 255]
        } else {
            [220, 30, 30, 255]
        };
    }
    let mut seen = None;
    loop {
        let t = match session.wait_tracking(seen, Duration::from_secs(5)) {
            Ok(Some(t)) => t,
            _ => return true,
        };
        seen = Some(t.seq);
        let picture = Picture::Bgra {
            data: &bgra,
            stride: w * 4,
        };
        if session.send(picture, &t).is_err() {
            return true;
        }
    }
}

/// Each eye as shown after some frames, and the views the compositor was
/// last handed; `None` where the desktop cannot code.
fn run<G: XrBackend>(
    gpu: &mut G,
    xr: &mut Xr<G>,
    read: fn(&mut G, TextureId) -> Vec<u8>,
) -> Option<(Vec<Vec<u8>>, u32)> {
    let host = RemoteHost::bind("127.0.0.1:0").unwrap();
    let addr = host.local_addr().unwrap();
    let desk = thread::spawn(move || desktop(host));
    let [w, h] = xr.eye_sizes()[0];
    let mut client = RemoteClient::connect(
        addr,
        Hello {
            eye_size: [w, h],
            refresh: 60.0,
            hevc: true,
            hdr: false,
        },
    )
    .unwrap();
    let mut presenter = Presenter::new(gpu, xr);
    let (mut seq, mut shown, mut eyes) = (0u32, 0u32, Vec::new());
    for _ in 0..600 {
        let Some(mut frame) = xr.begin_frame(gpu).expect("a frame") else {
            if xr.state() == SessionState::Exiting {
                break;
            }
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        let views = [0, 1].map(|k| View {
            pose: frame.eyes[k].pose,
            fov: frame.eyes[k].fov,
        });
        let tracking = Tracking {
            seq,
            time: frame.time,
            views,
            ..Tracking::default()
        };
        seq += 1;
        client.send_tracking(&tracking).unwrap();
        let remote = match client.poll(Duration::from_millis(200)) {
            Ok(r) => r,
            Err(RemoteError::Video(VideoError::Unsupported)) => {
                xr.end_frame(gpu, frame).unwrap();
                break;
            }
            Err(e) => panic!("{e}"),
        };
        if let Some(r) = &remote {
            // Drawn for this frame's own tracking: the views come back as
            // they were sent.
            assert_eq!(r.views, views);
            shown += 1;
        }
        presenter.present(gpu, &mut frame, remote.as_ref());
        if shown == 10 && eyes.is_empty() {
            eyes = frame.eyes.iter().map(|e| read(gpu, e.target)).collect();
        }
        xr.end_frame(gpu, frame).expect("the frame shows");
        if shown == 12 {
            xr.request_exit();
        }
    }
    presenter.release(gpu);
    drop(client);
    if !desk.join().unwrap() {
        eprintln!("no encoder here: skipped");
        return None;
    }
    Some((eyes, shown))
}

/// The mean of each channel over an image, four bytes a texel.
fn mean(px: &[u8]) -> [f64; 3] {
    let mut sum = [0f64; 3];
    for p in px.chunks(4) {
        for c in 0..3 {
            sum[c] += f64::from(p[c]);
        }
    }
    sum.map(|s| s / (px.len() / 4) as f64)
}

/// The left eye shows the picture's red half, the right its blue.
fn check(eyes: &[Vec<u8>], shown: u32, rgba: bool) {
    assert!(shown >= 10, "{shown} frames shown");
    assert_eq!(eyes.len(), 2);
    let (red, blue) = if rgba { (0, 2) } else { (2, 0) };
    let (l, r) = (mean(&eyes[0]), mean(&eyes[1]));
    assert!(
        l[red] > 150.0 && l[blue] < 80.0,
        "the left eye is red: {l:?}"
    );
    assert!(
        r[blue] > 150.0 && r[red] < 80.0,
        "the right eye is blue: {r:?}"
    );
}

#[test]
fn a_gles_session_shows_the_frames_drawn_for_it() {
    let mut gpu = Gles3Backend::new();
    let mut xr = match Xr::new(&mut gpu, &XrOptions::default()) {
        Ok(xr) => xr,
        Err(e) if skipped(&e) => {
            eprintln!("no OpenXR runtime here ({e}): skipped");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    if let Some((eyes, shown)) = run(&mut gpu, &mut xr, |gpu, t| gpu.read_texture(t)) {
        check(&eyes, shown, true);
    }
    xr.close(&mut gpu);
}

#[test]
fn a_vulkan_session_shows_the_frames_drawn_for_it() {
    let (mut xr, mut gpu) = match Xr::new_vulkan(&XrOptions::default()) {
        Ok(opened) => opened,
        Err(e) if skipped(&e) => {
            eprintln!("no OpenXR runtime with Vulkan here ({e}): skipped");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    if let Some((eyes, shown)) = run(&mut gpu, &mut xr, VulkanBackend::read_texture) {
        check(&eyes, shown, false);
    }
    xr.close(&mut gpu);
}
