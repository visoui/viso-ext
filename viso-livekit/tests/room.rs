//! Rooms on a LiveKit server of the tests' own: participants meet, send
//! each other data, publish and subscribe, and leave.

#![cfg(not(target_arch = "wasm32"))]

mod common;

use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

use common::{Proxy, Server, within};
use viso_livekit::{DataOptions, Room, RoomEvent, RoomOptions};

fn options() -> RoomOptions {
    // The loopback alone, no STUN server out on the internet.
    viso_rtc::testing::set_interfaces(Some(vec![Ipv4Addr::LOCALHOST.into()]));
    viso_rtc::testing::play_on_device(false);
    RoomOptions::default().ice_servers(Vec::new())
}

fn join(server: &Server, room: &str, identity: &str) -> Room {
    within(
        20,
        Room::connect(&server.url, &server.token(room, identity), options()),
    )
    .unwrap_or_else(|error| panic!("{identity} could not join: {error}"))
}

/// The first event of `room`'s that `pick` takes, within `seconds`.
fn until<T>(room: &Room, seconds: u64, mut pick: impl FnMut(RoomEvent) -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    loop {
        let left = deadline.saturating_duration_since(Instant::now()).as_secs() + 1;
        let event = within(left, room.next_event()).expect("the room was left");
        if let Some(picked) = pick(event) {
            return picked;
        }
    }
}

#[test]
fn participants_meet_send_each_other_data_and_leave() {
    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "lab", "ada");
    assert_eq!(ada.name(), "lab");
    assert_eq!(ada.local_participant().identity, "ada");
    let bob = join(&server, "lab", "bob");
    // Each knows the other: one was there, the other came.
    assert!(bob.participant("ada").is_some(), "{:?}", bob.participants());
    let came = until(&ada, 10, |event| match event {
        RoomEvent::ParticipantJoined(p) => Some(p),
        _ => None,
    });
    assert_eq!(came.identity, "bob");

    within(
        10,
        bob.send_data(b"hello".to_vec(), DataOptions::default().topic("chat")),
    )
    .unwrap();
    let message = until(&ada, 10, |event| match event {
        RoomEvent::Data(message) => Some(message),
        _ => None,
    });
    assert_eq!(message.from.as_deref(), Some("bob"));
    assert_eq!(message.payload, b"hello");
    assert_eq!(message.topic.as_deref(), Some("chat"));
    assert!(message.reliable);

    within(10, bob.disconnect());
    let left = until(&ada, 10, |event| match event {
        RoomEvent::ParticipantLeft(p) => Some(p),
        _ => None,
    });
    assert_eq!(left.identity, "bob");
    assert!(ada.participants().is_empty());
    within(10, ada.disconnect());
}

/// Pushes `seconds` of gray pictures into `video`, 30 a second, and a
/// tone into `audio`, 10 ms at a time.
fn film(
    video: viso_rtc::LocalVideo,
    audio: viso_rtc::LocalAudio,
    seconds: f32,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let (w, h) = (640u32, 360u32);
        let y = vec![120u8; (w * h) as usize];
        let uv = vec![128u8; (w * h / 2) as usize];
        let start = Instant::now();
        let mut tone = vec![0.0f32; 480];
        for k in 0..(seconds * 100.0) as u32 {
            let due = start + Duration::from_millis(10 * u64::from(k));
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            for (i, x) in tone.iter_mut().enumerate() {
                let t = (k as usize * 480 + i) as f32 / 48_000.0;
                *x = 0.3 * (std::f32::consts::TAU * 440.0 * t).sin();
            }
            audio.push(&tone, 48_000);
            if k % 3 == 0 {
                video.push(viso_rtc::VideoFrame {
                    width: w,
                    height: h,
                    pixels: viso_rtc::Pixels::Nv12 {
                        y: &y,
                        y_stride: w as usize,
                        uv: &uv,
                        uv_stride: w as usize,
                        matrix: viso_rtc::Matrix::Bt709,
                        full_range: false,
                    },
                    time: Duration::from_millis(10 * u64::from(k)),
                });
            }
        }
    })
}

#[test]
fn published_tracks_are_heard_and_seen_muted_and_taken_back() {
    use viso_livekit::{PublishOptions, RemoteTrack, TrackKind, TrackSource};
    use viso_rtc::{AudioSource, VideoInput};

    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "studio", "ada");
    let bob = join(&server, "studio", "bob");
    let mic = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default().name("mic")),
    )
    .unwrap();
    let camera = within(
        10,
        ada.publish_video(VideoInput::Pictures, PublishOptions::default()),
    )
    .unwrap();
    assert!(mic.sid().starts_with("TR_"), "{}", mic.sid());
    let tracks = ada.local_participant().tracks;
    assert_eq!(tracks.len(), 2, "{tracks:?}");
    let filming = film(camera.video().clone(), mic.audio().clone(), 6.0);

    // Bob is told of both, and gets them.
    let (mut heard, mut seen) = (None, None);
    while heard.is_none() || seen.is_none() {
        until(&bob, 15, |event| match event {
            RoomEvent::TrackSubscribed {
                participant,
                publication,
                track,
            } => {
                assert_eq!(participant.identity, "ada");
                match track {
                    RemoteTrack::Audio(audio) => {
                        assert_eq!(publication.sid, mic.sid());
                        assert_eq!(publication.kind, TrackKind::Audio);
                        assert_eq!(publication.name, "mic");
                        assert_eq!(publication.source, TrackSource::Microphone);
                        heard = Some(audio);
                    }
                    RemoteTrack::Video(video) => {
                        assert_eq!(publication.sid, camera.sid());
                        assert_eq!(publication.source, TrackSource::Camera);
                        seen = Some(video);
                    }
                    _ => {}
                }
                Some(())
            }
            _ => None,
        });
    }
    let (heard, seen) = (heard.unwrap(), seen.unwrap());
    // Sound plays as it is read: the device's, here the test's.
    let listening = {
        let heard = heard.clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let mut block = [0.0f32; 480];
            for k in 0..200u64 {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                heard.read(&mut block);
            }
        })
    };
    listening.join().unwrap();
    // Ada is heard speaking, her packets telling how loud.
    if !bob.active_speakers().iter().any(|s| s.identity == "ada") {
        until(&bob, 10, |event| match event {
            RoomEvent::ActiveSpeakers(now) if now.iter().any(|s| s.identity == "ada") => Some(()),
            _ => None,
        });
    }
    let pictures = seen.stats();
    assert!(pictures.frames > 20, "{pictures:?}");
    assert!(seen.size().is_some(), "{pictures:?}");
    let sound = heard.stats();
    assert!(sound.decoded > 50, "{sound:?}");

    // Muted, then taken back.
    camera.set_muted(true);
    let muted = until(&bob, 10, |event| match event {
        RoomEvent::TrackMuted {
            publication, muted, ..
        } => Some((publication.sid, muted)),
        _ => None,
    });
    assert_eq!(muted, (camera.sid().to_owned(), true));
    mic.unpublish();
    let gone = until(&bob, 10, |event| match event {
        RoomEvent::TrackUnpublished { publication, .. } => Some(publication.sid),
        _ => None,
    });
    assert_eq!(gone, mic.sid());
    filming.join().unwrap();
    within(10, ada.disconnect());
    within(10, bob.disconnect());
}

#[test]
fn data_goes_to_whom_it_is_for_lossy_or_not() {
    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "post", "ada");
    let bob = join(&server, "post", "bob");
    let cyd = join(&server, "post", "cyd");
    let data = |room: &Room| {
        until(room, 10, |event| match event {
            RoomEvent::Data(message) => Some(message),
            _ => None,
        })
    };
    let to_bob = DataOptions::default().lossy().topic("where").to("bob");
    within(10, ada.send_data(b"here".to_vec(), to_bob)).unwrap();
    let message = data(&bob);
    assert_eq!(message.from.as_deref(), Some("ada"));
    assert_eq!(message.payload, b"here");
    assert_eq!(message.topic.as_deref(), Some("where"));
    assert!(!message.reliable);
    // Cyd hears what goes to everyone, and only that.
    within(10, ada.send_data(b"all".to_vec(), DataOptions::default())).unwrap();
    assert_eq!(data(&cyd).payload, b"all");
    assert_eq!(data(&bob).payload, b"all");
    for room in [&ada, &bob, &cyd] {
        within(10, room.disconnect());
    }
}

#[test]
fn names_and_metadata_changed_are_told() {
    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "hall", "ada");
    let bob = join(&server, "hall", "bob");
    ada.set_metadata("{\"role\":\"host\"}").unwrap();
    let updated = until(&bob, 10, |event| match event {
        RoomEvent::ParticipantUpdated(p) if !p.metadata.is_empty() => Some(p),
        _ => None,
    });
    assert_eq!(updated.identity, "ada");
    assert_eq!(updated.metadata, "{\"role\":\"host\"}");
    ada.set_name("Ada L.").unwrap();
    let renamed = until(&bob, 10, |event| match event {
        RoomEvent::ParticipantUpdated(p) if p.name == "Ada L." => Some(p),
        _ => None,
    });
    assert_eq!(renamed.metadata, "{\"role\":\"host\"}");
    assert_eq!(bob.participant("ada").unwrap().name, "Ada L.");
    within(10, ada.disconnect());
    within(10, bob.disconnect());
}

#[test]
fn a_track_in_a_codec_one_cannot_decode_comes_to_it_in_h264() {
    use viso_livekit::{PublishOptions, RemoteTrack};
    use viso_rtc::{AudioSource, VideoCodec, VideoInput};

    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "codecs", "ada");
    // Bob takes H.264 alone; Cyd any codec.
    let bob = within(
        20,
        Room::connect(
            &server.url,
            &server.token("codecs", "bob"),
            options().video_codecs([VideoCodec::H264]),
        ),
    )
    .unwrap();
    let cyd = join(&server, "codecs", "cyd");
    let mic = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default()),
    )
    .unwrap();
    let camera = within(
        10,
        ada.publish_video(VideoInput::Pictures, PublishOptions::default()),
    )
    .unwrap();
    let best = VideoCodec::ALL.into_iter().find(|c| c.is_sent()).unwrap();
    let filming = film(camera.video().clone(), mic.audio().clone(), 10.0);
    let seen = |room: &Room| {
        until(room, 15, |event| match event {
            RoomEvent::TrackSubscribed {
                track: RemoteTrack::Video(video),
                ..
            } => Some(video),
            _ => None,
        })
    };
    let (for_bob, for_cyd) = (seen(&bob), seen(&cyd));
    // Each sees the pictures, Bob's coded again in H.264 where they were
    // not.
    let deadline = Instant::now() + Duration::from_secs(8);
    while (for_bob.stats().frames < 30 || for_cyd.stats().frames < 30) && Instant::now() < deadline
    {
        std::thread::sleep(Duration::from_millis(100));
    }
    eprintln!(
        "{best:?}: bob {:?}, cyd {:?}",
        for_bob.stats(),
        for_cyd.stats()
    );
    assert!(for_bob.stats().frames >= 30, "{:?}", for_bob.stats());
    assert!(for_cyd.stats().frames >= 30, "{:?}", for_cyd.stats());
    // The server knows the track by the best codec this side sends.
    let tracks = cyd.participant("ada").unwrap().tracks;
    let publication = tracks.iter().find(|t| t.sid == camera.sid()).unwrap();
    assert!(
        publication
            .mime_type
            .eq_ignore_ascii_case(best.media_type()),
        "{publication:?}"
    );
    filming.join().unwrap();
    for room in [&ada, &bob, &cyd] {
        within(10, room.disconnect());
    }
}

/// Reads `audio` as the device would, for `seconds`.
fn listen(audio: viso_rtc::RemoteAudio, seconds: u64) -> viso_rtc::AudioStats {
    let start = Instant::now();
    let mut block = [0.0f32; 480];
    for k in 0..seconds * 100 {
        let due = start + Duration::from_millis(10 * k);
        std::thread::sleep(due.saturating_duration_since(Instant::now()));
        audio.read(&mut block);
    }
    audio.stats()
}

#[test]
fn tracks_are_taken_only_as_asked_for() {
    use viso_livekit::{PublishOptions, RemoteTrack};
    use viso_rtc::AudioSource;

    let Some(server) = Server::start() else {
        return;
    };
    let ada = join(&server, "desk", "ada");
    let bob = within(
        20,
        Room::connect(
            &server.url,
            &server.token("desk", "bob"),
            options().auto_subscribe(false),
        ),
    )
    .unwrap();
    let mic = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default()),
    )
    .unwrap();
    let speaking = {
        let audio = mic.audio().clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let tone: Vec<f32> = (0..480)
                .map(|i| 0.3 * (std::f32::consts::TAU * 500.0 * i as f32 / 48_000.0).sin())
                .collect();
            for k in 0..1200u64 {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                audio.push(&tone, 48_000);
            }
        })
    };
    // Bob is told of it, and given it only once he asks.
    let subscribed = |room: &Room| {
        until(room, 10, |event| match event {
            RoomEvent::TrackPublished { .. } => panic!("told twice"),
            RoomEvent::TrackSubscribed {
                publication, track, ..
            } => Some((publication.sid, track)),
            _ => None,
        })
    };
    let published = until(&bob, 10, |event| match event {
        RoomEvent::TrackPublished { publication, .. } => Some(publication.sid),
        RoomEvent::TrackSubscribed { .. } => panic!("subscribed unasked"),
        _ => None,
    });
    assert_eq!(published, mic.sid());
    std::thread::sleep(Duration::from_secs(1));
    bob.set_subscribed(mic.sid(), true).unwrap();
    let (sid, track) = subscribed(&bob);
    assert_eq!(sid, mic.sid());
    let RemoteTrack::Audio(first) = track else {
        panic!("sound");
    };
    assert!(listen(first.clone(), 2).decoded > 50);

    // Let go of, and taken again.
    bob.set_subscribed(mic.sid(), false).unwrap();
    let gone = until(&bob, 10, |event| match event {
        RoomEvent::TrackUnsubscribed { publication, .. } => Some(publication.sid),
        _ => None,
    });
    assert_eq!(gone, mic.sid());
    std::thread::sleep(Duration::from_secs(1));
    assert!(first.is_ended());
    bob.set_subscribed(mic.sid(), true).unwrap();
    let (_, track) = subscribed(&bob);
    let RemoteTrack::Audio(again) = track else {
        panic!("sound");
    };
    assert!(listen(again, 2).decoded > 50);
    speaking.join().unwrap();
    within(10, ada.disconnect());
    within(10, bob.disconnect());
}

#[test]
fn a_session_whose_signal_was_lost_is_resumed() {
    use viso_livekit::{ConnectionState, PublishOptions, RemoteTrack};
    use viso_rtc::AudioSource;

    let Some(server) = Server::start() else {
        return;
    };
    let proxy = Proxy::start(&server);
    let ada = within(
        20,
        Room::connect(&proxy.url, &server.token("bay", "ada"), options()),
    )
    .unwrap();
    let bob = join(&server, "bay", "bob");
    let mic = within(
        10,
        ada.publish_audio(AudioSource::Samples, PublishOptions::default()),
    )
    .unwrap();
    let speaking = {
        let audio = mic.audio().clone();
        std::thread::spawn(move || {
            let start = Instant::now();
            let tone: Vec<f32> = (0..480)
                .map(|i| 0.3 * (std::f32::consts::TAU * 500.0 * i as f32 / 48_000.0).sin())
                .collect();
            for k in 0..1500u64 {
                let due = start + Duration::from_millis(10 * k);
                std::thread::sleep(due.saturating_duration_since(Instant::now()));
                audio.push(&tone, 48_000);
            }
        })
    };
    let heard = until(&bob, 10, |event| match event {
        RoomEvent::TrackSubscribed {
            track: RemoteTrack::Audio(audio),
            ..
        } => Some(audio),
        _ => None,
    });

    // The signal is cut: Ada is back, the room none the wiser.
    proxy.cut();
    let states: Vec<ConnectionState> = (0..2)
        .map(|_| {
            until(&ada, 20, |event| match event {
                RoomEvent::ConnectionState(state) => Some(state),
                RoomEvent::Disconnected(reason) => panic!("left: {reason:?}"),
                _ => None,
            })
        })
        .collect();
    assert_eq!(
        states,
        [ConnectionState::Reconnecting, ConnectionState::Connected]
    );
    assert_eq!(ada.connection_state(), ConnectionState::Connected);
    assert!(bob.participant("ada").is_some());
    within(10, ada.send_data(b"back".to_vec(), DataOptions::default())).unwrap();
    let message = until(&bob, 10, |event| match event {
        RoomEvent::Data(message) => Some(message),
        RoomEvent::ParticipantLeft(p) => panic!("{} left", p.identity),
        _ => None,
    });
    assert_eq!(message.payload, b"back");
    within(
        10,
        bob.send_data(b"welcome".to_vec(), DataOptions::default()),
    )
    .unwrap();
    let message = until(&ada, 10, |event| match event {
        RoomEvent::Data(message) => Some(message),
        _ => None,
    });
    assert_eq!(message.payload, b"welcome");
    // Her track goes on as it went.
    let before = heard.stats().decoded;
    assert!(listen(heard.clone(), 2).decoded > before + 50);
    speaking.join().unwrap();
    within(10, ada.disconnect());
    within(10, bob.disconnect());
}
