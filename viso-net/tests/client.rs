//! The client's ways, against a mock: the URL and headers it builds, the
//! status check, interceptors in order, tries again, timeouts, cancels,
//! bodies streamed and decoded.

#![cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(feature = "asun")]
use asun::{AsunDecode, AsunEncode};
use viso_net::{
    BoxFuture, CancelToken, Client, Error, Interceptor, Method, Mock, Recover, Reply, Request,
    Response, Retry, block_on,
};

#[cfg(feature = "asun")]
#[derive(Debug, Clone, PartialEq, AsunEncode, AsunDecode)]
struct User {
    id: i64,
    name: String,
    active: bool,
}

fn client(mock: &Mock) -> viso_net::ClientBuilder {
    Client::builder()
        .base_url("https://api.test/v1/")
        .transport(mock.clone())
}

#[test]
fn a_request_carries_the_clients_url_headers_and_query() {
    let mock = Mock::new().on(Method::Get, "/v1/users", |_| Reply::new(200).text("ok"));
    let api = client(&mock)
        .header("X-App", "notes")
        .header("Accept", "text/plain")
        .query("lang", "en")
        .build();
    let response = block_on(
        api.get("/users")
            .query("q", "a b")
            .header("accept", "text/*")
            .bearer("t0k")
            .send(),
    )
    .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(block_on(response.text()).unwrap(), "ok");
    let sent = &mock.requests()[0];
    assert_eq!(sent.url, "https://api.test/v1/users?lang=en&q=a%20b");
    assert_eq!(sent.headers.get("x-app"), Some("notes"));
    assert_eq!(
        sent.headers.get_all("ACCEPT").collect::<Vec<_>>(),
        ["text/*"]
    );
    assert_eq!(sent.headers.get("authorization"), Some("Bearer t0k"));
}

#[test]
fn a_status_not_taken_fails_with_the_response_to_read() {
    let mock = Mock::new().on(Method::Get, "/v1/gone", |_| Reply::new(404).text("no such"));
    let api = client(&mock).build();
    let Err(Error::Status(response)) = block_on(api.get("gone").send()) else {
        panic!("404 is not taken");
    };
    assert_eq!(response.status(), 404);
    assert_eq!(block_on(response.text()).unwrap(), "no such");
    let taken = block_on(api.get("gone").validate_status(|s| s < 500).send()).unwrap();
    assert_eq!(taken.status(), 404);
}

#[cfg(feature = "asun")]
#[test]
fn asun_goes_and_comes_as_text_or_binary() {
    let ann = User {
        id: 7,
        name: "Ann".into(),
        active: true,
    };
    for binary in [false, true] {
        let echo = ann.clone();
        let mock = Mock::new().on(Method::Post, "/v1/users", move |request| {
            let kind = request.headers.get("content-type").unwrap().to_owned();
            let decoded: User = if kind == viso_net::ASUN_BINARY {
                asun::decode_binary(request.body.bytes().unwrap()).unwrap()
            } else {
                asun::decode(std::str::from_utf8(request.body.bytes().unwrap()).unwrap()).unwrap()
            };
            assert_eq!(decoded, echo);
            Reply::new(201).asun(&decoded, kind == viso_net::ASUN_BINARY)
        });
        let api = client(&mock).asun(binary).build();
        let response = block_on(api.post("/users").asun(&ann).send()).unwrap();
        let back: User = block_on(response.asun()).unwrap();
        assert_eq!(back, ann);
        let accept = mock.requests()[0].headers.get("accept").unwrap().to_owned();
        assert!(accept.starts_with(if binary {
            viso_net::ASUN_BINARY
        } else {
            "application/asun,"
        }));
    }
}

struct Tag(&'static str, Arc<Mutex<Vec<String>>>);

impl Interceptor for Tag {
    fn request<'a>(&'a self, request: &'a mut Request) -> BoxFuture<'a, viso_net::Result<()>> {
        Box::pin(async move {
            self.1.lock().unwrap().push(format!("request {}", self.0));
            request.headers.append("X-Tag", self.0);
            Ok(())
        })
    }

    fn response<'a>(&'a self, response: Response) -> BoxFuture<'a, viso_net::Result<Response>> {
        Box::pin(async move {
            self.1.lock().unwrap().push(format!("response {}", self.0));
            Ok(response)
        })
    }
}

#[test]
fn interceptors_run_in_the_order_added() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mock = Mock::new().on(Method::Get, "/v1/x", |_| Reply::new(200));
    let api = client(&mock)
        .interceptor(Tag("a", log.clone()))
        .interceptor(Tag("b", log.clone()))
        .build();
    block_on(api.get("x").send()).unwrap();
    assert_eq!(
        *log.lock().unwrap(),
        ["request a", "request b", "response a", "response b"]
    );
    assert_eq!(
        mock.requests()[0]
            .headers
            .get_all("x-tag")
            .collect::<Vec<_>>(),
        ["a", "b"]
    );
}

#[test]
fn a_passing_failure_is_tried_again_where_safe() {
    let tries = Arc::new(AtomicU32::new(0));
    let counted = tries.clone();
    let mock = Mock::new().route(None, "/v1/flaky", move |_| {
        match counted.fetch_add(1, Ordering::SeqCst) {
            0 => Reply::error(Error::Offline),
            1 => Reply::new(503),
            _ => Reply::new(200).text("up"),
        }
    });
    let api = client(&mock)
        .interceptor(Retry::new(3).delay(Duration::from_millis(5)))
        .build();
    let response = block_on(api.get("flaky").send()).unwrap();
    assert_eq!(block_on(response.text()).unwrap(), "up");
    assert_eq!(tries.load(Ordering::SeqCst), 3);
    // A POST is not sent twice.
    tries.store(0, Ordering::SeqCst);
    assert!(matches!(
        block_on(api.post("flaky").send()),
        Err(Error::Offline)
    ));
    assert_eq!(tries.load(Ordering::SeqCst), 1);
}

struct Fallback;

impl Interceptor for Fallback {
    fn error<'a>(
        &'a self,
        error: Error,
        _request: &'a Request,
        _retries: u32,
    ) -> BoxFuture<'a, Recover> {
        Box::pin(async move {
            match error {
                Error::Offline => Recover::Respond(Response::ready(
                    200,
                    [("Content-Type", "text/plain")].into_iter().collect(),
                    b"cached".to_vec(),
                )),
                other => Recover::Fail(other),
            }
        })
    }
}

#[test]
fn an_error_interceptor_may_answer_instead() {
    let mock = Mock::new().on(Method::Get, "/v1/x", |_| Reply::error(Error::Offline));
    let api = client(&mock).interceptor(Fallback).build();
    let response = block_on(api.get("x").send()).unwrap();
    assert_eq!(block_on(response.text()).unwrap(), "cached");
}

#[test]
fn a_timeout_or_a_cancel_ends_a_request_that_hangs() {
    let mock = Mock::new()
        .on(Method::Get, "/v1/hang", |_| Reply::hang())
        .on(Method::Get, "/v1/late", |_| {
            Reply::new(200).delay(Duration::from_millis(500))
        });
    let api = client(&mock).timeout(Duration::from_millis(50)).build();
    let start = Instant::now();
    assert!(matches!(
        block_on(api.get("hang").send()),
        Err(Error::Timeout)
    ));
    assert!(start.elapsed() < Duration::from_millis(400));
    let api = client(&mock).build();
    let quiet = api
        .get("late")
        .read_timeout(Duration::from_millis(50))
        .send();
    assert!(matches!(block_on(quiet), Err(Error::Timeout)));
    let token = CancelToken::new();
    let pending = api.get("hang").cancel_with(&token).send();
    let canceller = token.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        canceller.cancel();
    });
    assert!(matches!(block_on(pending), Err(Error::Cancelled)));
    assert!(matches!(
        block_on(api.get("hang").cancel_with(&token).send()),
        Err(Error::Cancelled)
    ));
}
#[cfg(feature = "asun")]
fn rows_of<T>(content_type: &str, body: Vec<u8>, size: usize) -> viso_net::Result<Vec<T>>
where
    T: for<'de> asun::AsunDecode<'de> + for<'de> asun::AsunDecodeBinary<'de>,
{
    let content_type = content_type.to_owned();
    let mock = Mock::new().on(Method::Get, "/v1/users", move |_| {
        let chunks: Vec<Vec<u8>> = body.chunks(size.max(1)).map(<[u8]>::to_vec).collect();
        Reply::new(200)
            .header("Content-Type", content_type.clone())
            .chunks(chunks)
    });
    let api = client(&mock).build();
    let mut rows = block_on(api.get("users").send()).unwrap().asun_rows::<T>();
    let mut out = Vec::new();
    while let Some(row) = block_on(rows.next())? {
        out.push(row);
    }
    Ok(out)
}

#[cfg(feature = "asun")]
#[test]
fn asun_rows_decode_one_at_a_time_however_the_body_is_cut() {
    let users: Vec<User> = (0..40)
        .map(|id| User {
            id,
            name: ["Ann", "a,(b)\"\\", "https://a.test/x", " pad ", "名字"][id as usize % 5].into(),
            active: id % 2 == 0,
        })
        .collect();
    let text = asun::encode(&users).unwrap().into_bytes();
    let binary = asun::encode_binary(&users).unwrap();
    for size in [1, 2, 7, 64, usize::MAX] {
        assert_eq!(
            rows_of::<User>(viso_net::ASUN, text.clone(), size).unwrap(),
            users
        );
        let got = rows_of::<User>(viso_net::ASUN_BINARY, binary.clone(), size).unwrap();
        assert_eq!(got, users);
    }

    // Layout and comments between the tokens, and a byte-order mark.
    let laid_out = "\u{feff} /* users */ [ {id, name, active} ] /* : */ :\n (1, Ann, true) /* ) */ ,\n (2, \"B*/\", false)\n";
    let got = rows_of::<User>(viso_net::ASUN, laid_out.as_bytes().to_vec(), 3).unwrap();
    assert_eq!(
        got.iter().map(|u| u.name.as_str()).collect::<Vec<_>>(),
        ["Ann", "B*/"]
    );

    // Another shape is read whole; none at all is no rows.
    let numbers = rows_of::<i64>(viso_net::ASUN, b"[1, 2, 3]".to_vec(), 2).unwrap();
    assert_eq!(numbers, [1, 2, 3]);
    assert!(
        rows_of::<User>(viso_net::ASUN, b"[]".to_vec(), 1)
            .unwrap()
            .is_empty()
    );
    let none = asun::encode_binary(&Vec::<User>::new()).unwrap();
    assert!(
        rows_of::<User>(viso_net::ASUN_BINARY, none, 1)
            .unwrap()
            .is_empty()
    );

    // A body cut short, or with a broken row, fails.
    let cut = text[..text.len() - 3].to_vec();
    assert!(matches!(
        rows_of::<User>(viso_net::ASUN, cut, 5),
        Err(Error::Body(_))
    ));
    let cut = binary[..binary.len() - 1].to_vec();
    assert!(matches!(
        rows_of::<User>(viso_net::ASUN_BINARY, cut, 5),
        Err(Error::Body(_))
    ));
    let broken = b"[{id,name,active}]:(1,Ann,true)(2,Bo,false)".to_vec();
    assert!(matches!(
        rows_of::<User>(viso_net::ASUN, broken, 4),
        Err(Error::Body(_))
    ));
}

#[test]
fn a_body_streams_in_chunks_with_progress() {
    let mock = Mock::new().on(Method::Get, "/v1/file", |_| {
        Reply::new(200).chunks([b"ab".to_vec(), b"cde".to_vec(), b"f".to_vec()])
    });
    let api = client(&mock).build();
    let seen = Arc::new(AtomicU64::new(0));
    let got = seen.clone();
    let mut response = block_on(
        api.get("file")
            .on_receive(move |n, of| {
                assert_eq!(of, Some(6));
                got.store(n, Ordering::SeqCst);
            })
            .send(),
    )
    .unwrap();
    assert_eq!(response.content_length(), Some(6));
    let mut chunks = Vec::new();
    while let Some(chunk) = block_on(response.chunk()).unwrap() {
        chunks.push(chunk);
    }
    assert_eq!(chunks, [b"ab".to_vec(), b"cde".to_vec(), b"f".to_vec()]);
    assert_eq!(seen.load(Ordering::SeqCst), 6);
}

#[test]
fn a_bad_url_fails_before_anything_is_sent() {
    let mock = Mock::new();
    let api = Client::builder().transport(mock.clone()).build();
    assert!(matches!(
        block_on(api.get("/no-base").send()),
        Err(Error::Url(_))
    ));
    assert!(mock.requests().is_empty());
}

#[cfg(feature = "json")]
#[test]
fn json_goes_and_comes() {
    #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
    struct Note {
        id: u32,
        text: String,
    }
    let mock = Mock::new().on(Method::Put, "/v1/notes/1", |request| {
        assert_eq!(
            request.headers.get("content-type"),
            Some("application/json")
        );
        Reply::new(200).body("application/json", request.body.bytes().unwrap().to_vec())
    });
    let api = client(&mock).build();
    let note = Note {
        id: 1,
        text: "hi".into(),
    };
    let response = block_on(api.put("/notes/1").json(&note).send()).unwrap();
    assert_eq!(block_on(response.json::<Note>()).unwrap(), note);
}

#[test]
fn a_socket_sends_receives_and_closes() {
    use viso_net::Message;
    let mock = Mock::new().on_socket("/v1/live", |message| match message {
        Message::Text(text) => vec![Message::Text(text.to_uppercase()), Message::Binary(vec![1])],
        Message::Binary(bytes) => vec![Message::Binary(bytes.iter().rev().copied().collect())],
    });
    let api = client(&mock).header("X-App", "notes").build();
    let mut socket = block_on(
        api.websocket("live")
            .protocols(["chat", "v2"])
            .bearer("t0k")
            .connect(),
    )
    .unwrap();
    assert_eq!(socket.protocol(), Some("chat"));
    let opening = &mock.requests()[0];
    assert_eq!(opening.url, "wss://api.test/v1/live");
    assert_eq!(opening.headers.get("authorization"), Some("Bearer t0k"));
    assert_eq!(opening.headers.get("x-app"), Some("notes"));
    block_on(socket.send("hi")).unwrap();
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Text("HI".into()))
    );
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Binary(vec![1]))
    );
    block_on(socket.send(vec![1u8, 2, 3])).unwrap();
    assert_eq!(
        block_on(socket.receive()).unwrap(),
        Some(Message::Binary(vec![3, 2, 1]))
    );
    block_on(socket.close(1000, "bye")).unwrap();
    let Err(Error::Status(refused)) = block_on(api.websocket("/nowhere").connect()) else {
        panic!("a socket nowhere opens");
    };
    assert_eq!(refused.status(), 404);
    assert!(matches!(
        block_on(api.websocket("ftp://x/").connect()),
        Err(Error::Url(_))
    ));
}
