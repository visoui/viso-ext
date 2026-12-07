//! The default camera, through the provider this crate installs, on the
//! main thread with its run loop turning. Run without the test harness,
//! which would run it on a thread of its own.

#[cfg(any(
    target_vendor = "apple",
    target_os = "windows",
    target_os = "linux",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
))]
mod camera {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    use viso_camera::{PermissionState, TapFrame, TapPixels};
    use viso_media::{VideoEvent, VideoInfo, VideoPlayer, VideoSource};

    /// Turns the main run loop for `seconds`.
    #[cfg(target_vendor = "apple")]
    fn turn(seconds: f64) {
        use objc2_foundation::{NSDate, NSRunLoop};
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(seconds));
    }

    /// Waits `seconds`: the capture needs no loop of this thread's.
    #[cfg(not(target_vendor = "apple"))]
    fn turn(seconds: f64) {
        std::thread::sleep(Duration::from_secs_f64(seconds));
    }

    /// The default camera, opened and ready at its first picture; `None`,
    /// told why, where there is none, or the user has not let the process
    /// capture.
    fn opened() -> Option<(VideoPlayer, VideoInfo)> {
        let cameras = viso_media::cameras();
        if cameras.is_empty() {
            println!("no camera; skipped");
            return None;
        }
        assert!(cameras.iter().all(|c| !c.id.is_empty()));
        let request = viso_media::CameraRequest {
            width: 640,
            height: 480,
            ..Default::default()
        };
        let mut player = match VideoPlayer::open(&VideoSource::Camera(request)) {
            Ok(player) => player,
            Err(viso_media::VideoError::Denied) => {
                println!("the camera is refused; skipped");
                return None;
            }
            Err(error) => panic!("{error}"),
        };
        let start = Instant::now();
        loop {
            match player.poll() {
                Some(VideoEvent::Ready(info)) => return Some((player, info)),
                Some(VideoEvent::Failed(viso_media::VideoError::Denied)) => {
                    println!("the camera is refused; skipped");
                    return None;
                }
                Some(other) => panic!("{other:?}"),
                None => {}
            }
            if start.elapsed() > Duration::from_secs(10) {
                println!("the camera never answered (access not given?); skipped");
                return None;
            }
            turn(0.01);
        }
    }

    /// The default camera, where there is one the process may use: ready
    /// at its first picture, with no length; paused, it lets the camera go,
    /// and plays on when asked again. Skipped where there is none, or the
    /// user has not let the process capture.
    fn a_camera_plays_live_where_one_is_allowed() {
        let Some((mut player, info)) = opened() else {
            return;
        };
        println!(
            "camera: {}x{} at {:?}, facing {:?}",
            info.width, info.height, info.frame_rate, info.facing
        );
        assert!(info.width > 0 && info.height > 0);
        assert_eq!(
            (info.duration, info.seekable, info.audio),
            (None, false, false)
        );
        assert!(info.facing.is_some());
        let picture = |player: &mut VideoPlayer| {
            let start = Instant::now();
            loop {
                if let Some(frame) = player.frame() {
                    let mut rgba = Vec::new();
                    assert!(frame.copy_rgba(&mut rgba));
                    assert_eq!(rgba.len(), (frame.width * frame.height * 4) as usize);
                    return;
                }
                while player.poll().is_some() {}
                assert!(start.elapsed() < Duration::from_secs(5), "no picture");
                turn(0.01);
            }
        };
        picture(&mut player);
        player.play();
        assert!(player.is_playing());
        picture(&mut player);
        player.pause();
        turn(0.3);
        while player.frame().is_some() {}
        player.play();
        picture(&mut player);
        assert_eq!(player.position(), Duration::ZERO);
    }

    /// What a tap saw of a picture.
    #[derive(Debug, Clone, Copy)]
    struct Seen {
        width: u32,
        height: u32,
        time: Duration,
        facing: Option<viso_camera::CameraFacing>,
        /// Whether its texels cover its size.
        fits: bool,
    }

    impl Seen {
        fn of(frame: &TapFrame<'_>) -> Seen {
            let (w, h) = (frame.width as usize, frame.height as usize);
            let fits = w > 0
                && h > 0
                && match frame.pixels {
                    TapPixels::Bgra { data, stride } => {
                        stride >= w * 4 && data.len() >= stride * (h - 1) + w * 4
                    }
                    TapPixels::Nv12 {
                        y,
                        y_stride,
                        uv,
                        uv_stride,
                        ..
                    } => {
                        let chroma = w.div_ceil(2) * 2;
                        y_stride >= w
                            && uv_stride >= chroma
                            && y.len() >= y_stride * (h - 1) + w
                            && uv.len() >= uv_stride * (h.div_ceil(2) - 1) + chroma
                    }
                };
            Seen {
                width: frame.width,
                height: frame.height,
                time: frame.time,
                facing: frame.facing,
                fits,
            }
        }
    }

    /// A tap sees what the default camera captures while it plays, at the
    /// size it shows, its texels covering it, one after another in time;
    /// nothing before it plays, nor once it pauses. Skipped where there is
    /// no camera, or the process may not capture without asking.
    fn a_tap_sees_what_a_playing_camera_captures() {
        match viso_camera::permission().try_take() {
            Some(Ok(PermissionState::Granted)) => {}
            state => {
                println!("the camera is not allowed ({state:?}); skipped");
                return;
            }
        }
        let seen = Arc::new(Mutex::new(Vec::<Seen>::new()));
        let tap = viso_camera::tap({
            let seen = Arc::clone(&seen);
            move |frame| seen.lock().unwrap().push(Seen::of(frame))
        });
        let count = || seen.lock().unwrap().len();
        let Some((mut player, info)) = opened() else {
            return;
        };
        turn(0.3);
        assert_eq!(count(), 0, "a camera not playing hands nothing");
        player.play();
        let start = Instant::now();
        while count() < 10 {
            assert!(
                start.elapsed() < Duration::from_secs(5),
                "the tap saw nothing"
            );
            while player.poll().is_some() {}
            while player.frame().is_some() {}
            turn(0.01);
        }
        let pictures = seen.lock().unwrap().clone();
        println!(
            "tap: {} pictures of {}x{}, facing {:?}, over {:?}",
            pictures.len(),
            pictures[0].width,
            pictures[0].height,
            pictures[0].facing,
            pictures[pictures.len() - 1].time - pictures[0].time
        );
        for picture in &pictures {
            assert!(picture.fits, "{picture:?}");
            assert_eq!((picture.width, picture.height), (info.width, info.height));
            assert_eq!(picture.facing, info.facing);
        }
        assert!(pictures.windows(2).all(|p| p[0].time <= p[1].time));
        assert!(pictures[pictures.len() - 1].time > pictures[0].time);
        player.pause();
        turn(0.5);
        let paused = count();
        turn(0.5);
        assert_eq!(count(), paused, "a paused camera hands nothing");
        drop(tap);
    }

    pub fn run() {
        viso_camera::install();
        a_camera_plays_live_where_one_is_allowed();
        println!("test a_camera_plays_live_where_one_is_allowed ... ok");
        a_tap_sees_what_a_playing_camera_captures();
        println!("test a_tap_sees_what_a_playing_camera_captures ... ok");
    }
}

fn main() {
    #[cfg(any(
        target_vendor = "apple",
        target_os = "windows",
        target_os = "linux",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    camera::run();
}
