//! A call in the browser, the page the crate's web tests open: it calls
//! the side its address names through the test's server, sending its
//! microphone and camera, echoing what its channels carry, and telling the
//! server what it hears and sees.
//!
//! `?me=a&to=b&offer` makes the offer; without `offer` the page answers.
//! Told `stop`, it stops its camera's track, for the other side to see it
//! end. Built for `wasm32-unknown-unknown`
//! and served with its `wasm-bindgen` glue; natively it does nothing.

fn main() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    println!("this example runs in the browser: the web tests build and open it");
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
mod page {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use js_sys::{Function, Object, Promise, Reflect};
    use wasm_bindgen::JsCast;
    use wasm_bindgen::prelude::*;
    use wasm_bindgen_futures::{JsFuture, spawn_local};

    use viso_rtc::{
        AudioSource, DataChannel, Delivery, Event, Message, Peer, RemoteAudio, RemoteVideo,
        VideoInput,
    };

    #[wasm_bindgen]
    extern "C" {
        #[wasm_bindgen(js_name = fetch)]
        fn fetch_with(url: &str, init: &JsValue) -> Promise;
        type Response;
        #[wasm_bindgen(method)]
        fn text(this: &Response) -> Promise;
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

    async fn fetch(url: &str, body: Option<&str>) -> String {
        let init = Object::new();
        if let Some(body) = body {
            let _ = Reflect::set(&init, &"method".into(), &"POST".into());
            let _ = Reflect::set(&init, &"body".into(), &body.into());
        }
        let Ok(response) = JsFuture::from(fetch_with(url, &init)).await else {
            return String::new();
        };
        let response: Response = response.unchecked_into();
        match JsFuture::from(response.text()).await {
            Ok(text) => text.as_string().unwrap_or_default(),
            Err(_) => String::new(),
        }
    }

    /// The page's end of the test's signaling.
    #[derive(Clone)]
    struct Signal {
        me: String,
        to: String,
    }

    impl Signal {
        async fn send(&self, kind: &str, body: &str) {
            let url = format!("/send?from={}&to={}", self.me, self.to);
            fetch(&url, Some(&format!("{kind}\n{body}"))).await;
        }

        /// Tells the test `what`.
        async fn report(&self, what: &str) {
            let url = format!("/send?from={}&to=test", self.me);
            fetch(&url, Some(&format!("report\n{what}"))).await;
        }

        /// The next message for this page: its kind and body.
        async fn next(&self) -> (String, String) {
            loop {
                let text = fetch(&format!("/poll?me={}", self.me), None).await;
                if let Some((kind, body)) = text.split_once('\n') {
                    return (kind.to_owned(), body.to_owned());
                }
            }
        }
    }

    /// What the page heard and saw of the other side.
    #[derive(Default)]
    struct Heard {
        audio: Option<RemoteAudio>,
        video: Option<RemoteVideo>,
    }

    #[wasm_bindgen(start)]
    fn start() {
        let signal = Signal {
            me: param("me").unwrap_or_else(|| "a".into()),
            to: param("to").unwrap_or_else(|| "b".into()),
        };
        let failed = signal.clone();
        std::panic::set_hook(Box::new(move |info| {
            let url = format!("/send?from={}&to=test", failed.me);
            send_beacon(&url, &format!("report\nerror {info}"));
        }));
        spawn_local(run(signal));
    }

    async fn run(signal: Signal) {
        let offers = param("offer").is_some();
        let peer = Peer::new(Default::default()).unwrap();
        let chat = offers.then(|| peer.open_channel("chat", Delivery::Ordered).unwrap());
        let mic = peer.add_audio(AudioSource::Microphone).unwrap();
        let camera = peer.add_video(VideoInput::Pictures).unwrap();
        let mut feed = Some(camera.send_camera());
        signal
            .report(&format!("tracks {} {}", mic.track_id(), camera.track_id()))
            .await;
        let heard = Rc::new(RefCell::new(Heard::default()));
        let stop = Rc::new(Cell::new(false));

        spawn_local(events(peer.clone(), signal.clone(), heard.clone(), offers));
        spawn_local(signaling(peer.clone(), signal.clone(), stop.clone()));
        if offers {
            let offer = peer.create_offer().await.unwrap();
            signal.send("offer", &offer).await;
        }
        if let Some(chat) = chat {
            spawn_local(talk(chat, signal.clone()));
        }

        // What comes of the other side, told four times a second.
        loop {
            sleep(250).await;
            let (level, ended) = {
                let heard = heard.borrow();
                match &heard.audio {
                    Some(audio) => (audio.level(), audio.is_ended()),
                    None => (0.0, false),
                }
            };
            signal.report(&format!("heard {level:.3} {ended}")).await;
            let seen = heard.borrow().video.clone();
            if let Some(video) = seen {
                let mut picture = None;
                video.frame(|frame| {
                    let lit = match frame.pixels {
                        viso_rtc::Pixels::Bgra { data, .. } => data.iter().any(|&b| b > 40),
                        _ => false,
                    };
                    picture = Some((frame.width, frame.height, lit));
                });
                let stats = video.stats();
                let (w, h, lit) = picture.unwrap_or((0, 0, false));
                signal
                    .report(&format!(
                        "seen {w}x{h} {lit} {} {}",
                        stats.frames,
                        video.is_ended()
                    ))
                    .await;
            }
            if stop.get() && feed.take().is_some() {
                camera.stop();
                signal.report("stopped").await;
            }
            let stats = peer.stats();
            signal
                .report(&format!(
                    "stats {} {}",
                    stats.rtt.is_some(),
                    stats.codecs.join(",")
                ))
                .await;
        }
    }

    /// Passes the call's events on: its candidates to the other side,
    /// what it is told to the test, the other side's channels echoed.
    async fn events(peer: Peer, signal: Signal, heard: Rc<RefCell<Heard>>, offers: bool) {
        while let Some(event) = peer.next_event().await {
            match event {
                Event::Candidate(candidate) => signal.send("candidate", &candidate).await,
                Event::CandidatesDone => signal.send("candidate", "").await,
                Event::State(state) => signal.report(&format!("state {state:?}")).await,
                Event::Channel(channel) => {
                    signal
                        .report(&format!(
                            "channel {} {:?}",
                            channel.label(),
                            channel.delivery()
                        ))
                        .await;
                    spawn_local(echo(channel));
                }
                Event::Audio(audio) => {
                    signal
                        .report(&format!("audio {} {}", audio.stream_id(), audio.track_id()))
                        .await;
                    heard.borrow_mut().audio = Some(audio);
                }
                Event::Video(video) => {
                    signal
                        .report(&format!("video {} {}", video.stream_id(), video.track_id()))
                        .await;
                    heard.borrow_mut().video = Some(video);
                }
                Event::NegotiationNeeded if offers => {
                    let offer = peer.create_offer().await.unwrap();
                    signal.send("offer", &offer).await;
                }
                Event::NegotiationNeeded => signal.send("negotiate", "").await,
                Event::Quality(quality) => signal.report(&format!("quality {quality:?}")).await,
                _ => {}
            }
        }
        signal.report("closed").await;
    }

    /// Takes what the other side and the test send through the signaling,
    /// raising `stop` when the test asks the camera stopped.
    async fn signaling(peer: Peer, signal: Signal, stop: Rc<Cell<bool>>) {
        loop {
            let (kind, body) = signal.next().await;
            match kind.as_str() {
                "offer" => {
                    let answer = peer.accept_offer(&body).await.unwrap();
                    signal.send("answer", &answer).await;
                }
                "answer" => peer.accept_answer(&body).await.unwrap(),
                "candidate" => peer.add_candidate(&body).unwrap(),
                "negotiate" => {
                    let offer = peer.create_offer().await.unwrap();
                    signal.send("offer", &offer).await;
                }
                "stop" => stop.set(true),
                "close" => {
                    peer.close();
                    return;
                }
                _ => {}
            }
        }
    }

    /// Sends a greeting and bytes on `chat`, telling the test what comes
    /// back.
    async fn talk(chat: DataChannel, signal: Signal) {
        chat.send("hello").await.unwrap();
        chat.send(vec![7u8; 100 * 1024]).await.unwrap();
        while let Some(message) = chat.receive().await {
            match message {
                Message::Text(text) => signal.report(&format!("echo {text}")).await,
                Message::Binary(bytes) => {
                    let whole = bytes.iter().all(|&b| b == 7);
                    signal
                        .report(&format!("echo {} bytes {whole}", bytes.len()))
                        .await;
                }
            }
        }
    }

    /// Sends back what `channel` carries.
    async fn echo(channel: DataChannel) {
        while let Some(message) = channel.receive().await {
            if channel.send(message).await.is_err() {
                return;
            }
        }
    }
}
