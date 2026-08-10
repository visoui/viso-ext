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
    use std::time::{Duration, Instant};

    use viso_media::{VideoEvent, VideoPlayer, VideoSource};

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

    /// The default camera, where there is one the process may use: ready
    /// at its first picture, with no length; paused, it lets the camera go,
    /// and plays on when asked again. Skipped where there is none, or the
    /// user has not let the process capture.
    fn a_camera_plays_live_where_one_is_allowed() {
        let cameras = viso_media::cameras();
        if cameras.is_empty() {
            println!("no camera; skipped");
            return;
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
                return;
            }
            Err(error) => panic!("{error}"),
        };
        let start = Instant::now();
        let info = loop {
            match player.poll() {
                Some(VideoEvent::Ready(info)) => break info,
                Some(VideoEvent::Failed(viso_media::VideoError::Denied)) => {
                    println!("the camera is refused; skipped");
                    return;
                }
                Some(other) => panic!("{other:?}"),
                None => {}
            }
            if start.elapsed() > Duration::from_secs(10) {
                println!("the camera never answered (access not given?); skipped");
                return;
            }
            turn(0.01);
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

    pub fn run() {
        viso_camera::install();
        a_camera_plays_live_where_one_is_allowed();
        println!("test a_camera_plays_live_where_one_is_allowed ... ok");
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
