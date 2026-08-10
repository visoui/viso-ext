//! The platform's transport against a server of the test's own on the
//! loopback: what is sent arrives, redirects, statuses, a body streamed and
//! held back, timeouts and cancels.

#![cfg(not(target_arch = "wasm32"))]

use std::net::TcpListener;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use viso_net::{Client, Error, Form, Message, WebSocket, block_on};

mod server;

use server::pattern;

/// The server's address, started once.
fn server() -> &'static str {
    static ADDRESS: OnceLock<String> = OnceLock::new();
    ADDRESS.get_or_init(|| {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || server::run(listener));
        address
    })
}

/// The platform's client on the test server; `None` where the platform has
/// no transport yet.
fn client() -> Option<Client> {
    let client = Client::builder().base_url(server()).build();
    match block_on(client.get("/status/204").send()) {
        Err(Error::Unsupported) => None,
        _ => Some(client),
    }
}

#[test]
fn what_is_sent_arrives() {
    let Some(api) = client() else { return };
    let response = block_on(api.post("/echo").header("X-One", "1").text("héllo").send()).unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.content_type(), Some("text/plain"));
    assert_eq!(
        block_on(response.text()).unwrap(),
        "POST\nx-one: 1\n\nhéllo"
    );
}

#[test]
fn redirects_are_followed_as_far_as_allowed() {
    let Some(api) = client() else { return };
    let response = block_on(api.get("/redirect/3").send()).unwrap();
    assert!(
        response.url().ends_with("/redirect/0"),
        "{}",
        response.url()
    );
    assert_eq!(block_on(response.text()).unwrap(), "landed");
    let stopped = block_on(
        api.get("/redirect/3")
            .redirects(0)
            .validate_status(|s| s == 302)
            .send(),
    )
    .unwrap();
    assert_eq!(stopped.status(), 302);
    assert_eq!(stopped.header("location"), Some("/redirect/2"));
    let Err(Error::Status(response)) = block_on(api.get("/status/503").send()) else {
        panic!("503 is not taken");
    };
    assert_eq!(response.status(), 503);
}

#[test]
fn credentials_go_to_no_other_origin() {
    let Some(api) = client() else { return };
    let echo = |path: &str| {
        let response = block_on(api.get(path).bearer("t0k").send()).unwrap();
        block_on(response.text()).unwrap()
    };
    assert_eq!(echo("/to/echo"), "GET\nauthorization: Bearer t0k\n\n");
    assert_eq!(echo("/away/echo"), "GET\n\n");
}

#[test]
fn a_body_comes_as_it_is_sent() {
    let Some(api) = client() else { return };
    let start = Instant::now();
    let mut response = block_on(api.get("/slow").send()).unwrap();
    let mut chunks = Vec::new();
    while let Some(chunk) = block_on(response.chunk()).unwrap() {
        chunks.push((start.elapsed(), chunk));
    }
    let body: Vec<u8> = chunks.iter().flat_map(|(_, c)| c.clone()).collect();
    assert_eq!(body, b"one,two,three");
    assert!(chunks.len() >= 2, "{} chunks", chunks.len());
    assert!(
        chunks[0].0 < Duration::from_millis(250),
        "{:?}",
        chunks[0].0
    );
}

#[test]
fn a_big_body_read_slowly_arrives_whole() {
    let Some(api) = client() else { return };
    let received = Arc::new(AtomicU64::new(0));
    let seen = received.clone();
    let mut response = block_on(
        api.get("/big/16")
            .on_receive(move |n, _| seen.store(n, Ordering::Relaxed))
            .send(),
    )
    .unwrap();
    assert_eq!(response.content_length(), Some(16 << 20));
    let mut at = 0;
    let mut most_ahead = 0;
    while let Some(chunk) = block_on(response.chunk()).unwrap() {
        for (i, &byte) in chunk.iter().enumerate() {
            assert_eq!(byte, pattern(at + i), "at {}", at + i);
        }
        at += chunk.len();
        most_ahead = most_ahead.max(received.load(Ordering::Relaxed) as usize - at);
        if at < 8 << 20 {
            std::thread::sleep(Duration::from_micros(200));
        }
    }
    eprintln!("AHEAD {most_ahead}");
    assert_eq!(at, 16 << 20);
    // Held back past 4 MiB, the transport runs a chunk ahead at most.
    assert!(most_ahead < 10 << 20, "{most_ahead} bytes ahead");
}

#[test]
fn a_body_held_back_holds_no_other_request() {
    let Some(api) = client() else { return };
    let held = block_on(api.get("/big/32").send()).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    let start = Instant::now();
    let other = block_on(api.post("/echo").text("hi").send()).unwrap();
    assert_eq!(block_on(other.text()).unwrap(), "POST\n\nhi");
    assert!(
        start.elapsed() < Duration::from_secs(2),
        "{:?}",
        start.elapsed()
    );
    drop(held);
}

#[test]
fn a_quiet_server_times_out_and_a_dropped_request_stops() {
    let Some(api) = client() else { return };
    let start = Instant::now();
    let quiet = api
        .get("/hang")
        .read_timeout(Duration::from_millis(300))
        .send();
    assert!(matches!(block_on(quiet), Err(Error::Timeout)));
    assert!(start.elapsed() < Duration::from_secs(3));
    let response = block_on(api.get("/big/32").send()).unwrap();
    drop(response);
    let total = api.get("/hang").timeout(Duration::from_millis(200)).send();
    assert!(matches!(block_on(total), Err(Error::Timeout)));
}

#[test]
fn an_upload_tells_its_progress() {
    let Some(api) = client() else { return };
    let sent = Arc::new(AtomicU64::new(0));
    let seen = sent.clone();
    let body = vec![b'x'; 2 << 20];
    let response = block_on(
        api.post("/echo")
            .body("application/octet-stream", body)
            .on_send(move |n, of| {
                assert_eq!(of, Some(2 << 20));
                seen.store(n, Ordering::Relaxed);
            })
            .send(),
    )
    .unwrap();
    let echoed = block_on(response.bytes()).unwrap();
    assert_eq!(echoed.len(), "POST\n\n".len() + (2 << 20));
    assert_eq!(sent.load(Ordering::Relaxed), 2 << 20);
}

/// A file of `n` bytes of the pattern, under the system's temporary place.
fn scratch(name: &str, n: usize) -> std::path::PathBuf {
    let path = std::env::temp_dir().join(format!("viso-net-{}-{name}", std::process::id()));
    std::fs::write(&path, (0..n).map(pattern).collect::<Vec<u8>>()).unwrap();
    path
}

#[test]
fn a_file_goes_up_as_it_is_read_and_again_where_asked() {
    let Some(api) = client() else { return };
    let path = scratch("up", 3 << 20);
    for route in ["/echo", "/keep/echo"] {
        let sent = Arc::new(AtomicU64::new(0));
        let seen = sent.clone();
        let response = block_on(
            api.put(route)
                .file("application/octet-stream", &path)
                .on_send(move |n, of| {
                    assert_eq!(of, Some(3 << 20));
                    seen.store(n, Ordering::Relaxed);
                })
                .send(),
        )
        .unwrap();
        let echoed = block_on(response.bytes()).unwrap();
        assert_eq!(&echoed[..5], b"PUT\n\n", "{route}");
        assert!(
            echoed[5..]
                .iter()
                .enumerate()
                .all(|(i, &b)| b == pattern(i)),
            "{route}"
        );
        assert_eq!(echoed.len(), 5 + (3 << 20), "{route}");
        assert_eq!(sent.load(Ordering::Relaxed), 3 << 20, "{route}");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_form_goes_up_with_its_file() {
    let Some(api) = client() else { return };
    let path = scratch("form.bin", 70_000);
    let form = Form::new()
        .text("title", "Notes")
        .file("doc", &path, "application/octet-stream");
    let response = block_on(api.post("/echo").multipart(form).send()).unwrap();
    let echoed = block_on(response.bytes()).unwrap();
    let text = String::from_utf8_lossy(&echoed);
    assert!(
        text.contains("name=\"title\"\r\n\r\nNotes\r\n"),
        "{text:.300}"
    );
    let file_name = path.file_name().unwrap().to_string_lossy();
    assert!(text.contains(&format!("name=\"doc\"; filename=\"{file_name}\"")));
    let file: Vec<u8> = (0..70_000).map(pattern).collect();
    assert!(echoed.windows(file.len()).any(|w| w == file));
    assert!(text.ends_with("--\r\n"));
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn a_body_is_saved_as_it_comes_and_none_is_left_when_it_fails() {
    let Some(api) = client() else { return };
    let path = std::env::temp_dir().join(format!("viso-net-{}-down", std::process::id()));
    let mut part = path.as_os_str().to_owned();
    part.push(".part");
    let response = block_on(api.get("/big/4").send()).unwrap();
    assert_eq!(block_on(response.save(&path)).unwrap(), 4 << 20);
    let saved = std::fs::read(&path).unwrap();
    assert!(saved.len() == 4 << 20 && saved.iter().enumerate().all(|(i, &b)| b == pattern(i)));
    assert!(!std::path::Path::new(&part).exists());
    std::fs::remove_file(&path).unwrap();
    let hung = block_on(
        api.get("/slow")
            .read_timeout(Duration::from_millis(50))
            .send(),
    )
    .unwrap();
    assert!(matches!(block_on(hung.save(&path)), Err(Error::Timeout)));
    assert!(!path.exists() && !std::path::Path::new(&part).exists());
}

#[test]
fn an_unreachable_server_fails_to_connect() {
    let Some(_) = client() else { return };
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let api = Client::new();
    let result = block_on(api.get(&format!("http://{address}/")).send());
    assert!(matches!(result, Err(Error::Connect(_))), "{result:?}");
}

/// A socket open on the test server, `None` where the platform has none.
fn socket(api: &Client) -> Option<WebSocket> {
    match block_on(api.websocket("/ws").protocols(["chat", "other"]).connect()) {
        Err(Error::Unsupported) => None,
        socket => Some(socket.unwrap()),
    }
}

#[test]
fn a_socket_echoes_what_it_sends_and_closes_as_the_server_asks() {
    let Some(api) = client() else { return };
    let Some(mut socket) = socket(&api) else {
        return;
    };
    assert_eq!(socket.protocol(), Some("chat"));
    block_on(socket.send("héllo")).unwrap();
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Text("héllo".into()))
    );
    // Past what a platform takes in one message by default.
    let big: Vec<u8> = (0..3 << 20).map(pattern).collect();
    block_on(socket.send(big.clone())).unwrap();
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Binary(big))
    );
    block_on(socket.send("close")).unwrap();
    assert_eq!(block_on(socket.receive()).unwrap(), None);
    assert_eq!(socket.closed(), Some((4000, "asked".into())));
    assert!(block_on(socket.send("more")).is_err());
}

#[test]
fn a_socket_read_slowly_misses_nothing_and_closes_as_the_app_asks() {
    let Some(api) = client() else { return };
    let Some(mut socket) = socket(&api) else {
        return;
    };
    // Past the count held for the app, so the reading is held back.
    block_on(socket.send("many 3000")).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    for i in 0..3000 {
        let Some(Message::Text(text)) = block_on(socket.receive()).unwrap() else {
            panic!("message {i} did not come");
        };
        assert!(text.starts_with(&format!("{i:08} ")), "{i}: {}", &text[..8]);
    }
    block_on(socket.send("still")).unwrap();
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Text("still".into()))
    );
    block_on(socket.close(1000, "bye")).unwrap();
}

#[test]
fn a_socket_refused_or_unanswered_fails() {
    let Some(api) = client() else { return };
    if socket(&api).is_none() {
        return;
    }
    let refused = block_on(api.websocket("/status/404").connect());
    let Err(Error::Status(response)) = refused else {
        panic!("{refused:?}");
    };
    assert_eq!(response.status(), 404);
    let started = Instant::now();
    let quiet = block_on(
        api.websocket("/hang")
            .timeout(Duration::from_millis(300))
            .connect(),
    );
    assert!(matches!(quiet, Err(Error::Timeout)), "{quiet:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = closed.local_addr().unwrap();
    drop(closed);
    let unreachable = block_on(
        Client::new()
            .websocket(&format!("ws://{address}/"))
            .connect(),
    );
    assert!(
        matches!(unreachable, Err(Error::Connect(_))),
        "{unreachable:?}"
    );
}
