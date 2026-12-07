//! A room in the browser, the page the crate's web tests open: it joins
//! the room of the LiveKit server on the loopback port its address names,
//! with the token it names, publishes its microphone and camera, greets the
//! room, and tells the test's server what it hears and sees. Built for
//! `wasm32-unknown-unknown` and served with its `wasm-bindgen` glue;
//! natively it does nothing.

fn main() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    println!("this example runs in the browser: the web tests build and open it");
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod page {
    use std::cell::RefCell;
    use std::rc::Rc;

    use js_sys::{Function, Object, Promise, Reflect};
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use viso_livekit::{DataOptions, PublishOptions, RemoteTrack, Room, RoomEvent, RoomOptions};
    use viso_rtc::{AudioSource, Pixels, RemoteAudio, RemoteVideo, VideoInput};

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = fetch)]
        fn fetch_with(url: &str, init: &JsValue) -> Promise;
        #[wasm_bindgen(js_namespace = navigator, js_name = sendBeacon)]
        fn send_beacon(url: &str, data: &str) -> bool;
        #[wasm_bindgen(js_name = setTimeout)]
        fn set_timeout(f: &Function, ms: i32) -> i32;
    }

    /// The page's address's `key`, where it is there.
    fn param(key: &str) -> Option<String> {
        let location = Reflect::get(&js_sys::global(), &"location".into()).ok()?;
        let search = Reflect::get(&location, &"search".into())
            .ok()?
            .as_string()?;
        search.trim_start_matches('?').split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            (k == key).then(|| v.to_owned())
        })
    }

    async fn sleep(ms: i32) {
        let wait = Promise::new(&mut |resolve, _| {
            set_timeout(&resolve, ms);
        });
        let _ = JsFuture::from(wait).await;
    }

    /// Tells the test `kind` and `body`.
    async fn tell(kind: &str, body: &str) {
        let init = Object::new();
        let _ = Reflect::set(&init, &"method".into(), &"POST".into());
        let _ = Reflect::set(&init, &"body".into(), &format!("{kind}\n{body}").into());
        let _ = JsFuture::from(fetch_with("/send", &init)).await;
    }

    /// What the page hears and sees of the room.
    #[derive(Default)]
    struct Heard {
        audio: Option<RemoteAudio>,
        video: Option<RemoteVideo>,
    }

    #[wasm_bindgen(start)]
    fn start() {
        std::panic::set_hook(Box::new(|info| {
            send_beacon("/send", &format!("error\n{info}"));
        }));
        spawn_local(run());
    }

    async fn run() {
        let port = param("port").unwrap_or_default();
        let token = param("token").unwrap_or_default();
        let room = match Room::connect(
            &format!("ws://127.0.0.1:{port}"),
            &token,
            RoomOptions::default(),
        )
        .await
        {
            Ok(room) => room,
            Err(error) => return tell("error", &format!("connect: {error}")).await,
        };
        tell("connected", &room.local_participant().identity).await;
        let mic = room
            .publish_audio(AudioSource::Microphone, PublishOptions::default())
            .await
            .unwrap();
        let camera = room
            .publish_video(VideoInput::Pictures, PublishOptions::default())
            .await
            .unwrap();
        let _feed = camera.video().send_camera();
        tell("published", &format!("{} {}", mic.sid(), camera.sid())).await;
        room.send_data("hello from the page", DataOptions::default())
            .await
            .unwrap();

        let heard = Rc::new(RefCell::new(Heard::default()));
        spawn_local(watch(heard.clone()));
        while let Some(event) = room.next_event().await {
            match event {
                RoomEvent::TrackSubscribed {
                    participant, track, ..
                } => match track {
                    RemoteTrack::Audio(audio) => {
                        tell("subscribed", &format!("{} audio", participant.identity)).await;
                        heard.borrow_mut().audio = Some(audio);
                    }
                    RemoteTrack::Video(video) => {
                        tell("subscribed", &format!("{} video", participant.identity)).await;
                        heard.borrow_mut().video = Some(video);
                    }
                    _ => {}
                },
                RoomEvent::Data(message) => {
                    let from = message.from.unwrap_or_default();
                    let text = String::from_utf8_lossy(&message.payload).into_owned();
                    tell("data", &format!("{from} {text}")).await;
                }
                RoomEvent::Disconnected(why) => {
                    tell("left", &format!("{why:?}")).await;
                    return;
                }
                _ => {}
            }
        }
        drop((mic, camera));
    }

    /// Tells what comes of the room's tracks, four times a second.
    async fn watch(heard: Rc<RefCell<Heard>>) {
        loop {
            sleep(250).await;
            let level = heard.borrow().audio.as_ref().map_or(0.0, |a| a.level());
            tell("heard", &format!("{level:.3}")).await;
            let seen = heard.borrow().video.clone();
            if let Some(video) = seen {
                let mut lit = false;
                video.frame(|frame| {
                    if let Pixels::Bgra { data, .. } = frame.pixels {
                        lit = data.iter().any(|&b| b > 40);
                    }
                });
                let stats = video.stats();
                let body = format!("{}x{} {lit} {}", stats.width, stats.height, stats.frames);
                tell("seen", &body).await;
            }
        }
    }
}
