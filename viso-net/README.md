# viso-net

[![crates.io](https://img.shields.io/crates/v/viso-net.svg)](https://crates.io/crates/viso-net)
[![docs.rs](https://docs.rs/viso-net/badge.svg)](https://docs.rs/viso-net)
[![license](https://img.shields.io/crates/l/viso-net.svg)](#license)

HTTP, WebSocket and WebTransport for Viso apps, over each
platform's own network stack.

One client, set up once — a base URL, headers, timeouts, interceptors —
sends requests through URLSession on macOS and iOS, HttpURLConnection
on Android, libcurl on Linux and the BSDs, WinHTTP on Windows and
`fetch` on the web, and is built for the target alone, so an app
carries no other platform's code and gets the system's certificates,
proxies, VPN and cookies. Bodies go and come as bytes, text, a form,
JSON (the `json` feature) or ASUN (the `asun` feature, on by default),
and stream as they arrive, a list of ASUN rows decoded row by row; a file goes up read as it is sent, alone or
in a multipart `Form`, and a body comes down into one with
`Response::save`, each telling its progress. A `WebSocket` opens
through the same client and its interceptors, and sends and receives
text and binary messages, those the app has not taken holding the
connection back. With the `webtransport` feature a `WebTransport`
session opens the same way and carries streams each way and datagrams
over HTTP/3: the browser's own on the web, elsewhere QUIC the crate
carries, since no platform's stack has it.

```rust
let api = viso_net::Client::builder()
    .base_url("https://api.example.com/v1")
    .timeout(Duration::from_secs(15))
    .asun(false)
    .interceptor(viso_net::Retry::new(2))
    .on_request(|request| {
        request.headers.set("Authorization", format!("Bearer {}", token()));
        Ok(())
    })
    .build();

let users: Vec<User> = api.get("/users").query("page", 2).send().await?.asun().await?;
api.post("/users").asun(&new_user).send().await?;
let mut rows = api.get("/users").send().await?.asun_rows::<User>();
while let Some(user) = rows.next().await? {
    show(user);
}

let form = viso_net::Form::new().text("title", "Trip").file("photo", &path, "image/jpeg");
api.post("/photos").multipart(form).on_send(|sent, of| show(sent, of)).send().await?;
api.get("/backup").send().await?.save(&backup_path).await?;

let mut socket = api.websocket("/live").protocols(["v1"]).connect().await?;
socket.send("hello").await?;
while let Some(message) = socket.receive().await? {
    show(message);
}
```

```rust
let session = api.webtransport("/game").connect().await?;
let (mut send, recv) = session.open_bi().await?;
send.write(b"join").await?;
send.finish()?;
let welcome = recv.read_to_end(64 << 10).await?;
session.send_datagram(&position)?;
while let Some(datagram) = session.receive_datagram().await? {
    show(datagram);
}
```

A datagram arrives whole or not at all, in any order; clones of a
session share it, so one task may read datagrams while another takes
the streams the server opens. A server of the app's own with a
certificate of its own making is trusted by its hash
(`.certificate_hash(hash)`), as the browser's `serverCertificateHashes`.
The QUIC the crate carries adds about 1.6 MiB to a release build, so the
feature is off by default.

The futures need no async runtime: the transport answers from its own
thread and wakes them, so the UI's tasks await them as they are
(`cx.spawn_then(api.get("/me").send(), |cx, me| …)`), and so does any
executor. Dropping a request's future cancels it, as does its
`CancelToken`; a status other than 2xx fails it with
`Error::Status`, the response there to read. Tests answer from a
`Mock` instead of a server.

An Android app declares the network in `Viso.toml`
(`[package.permissions] network`) to reach it in a release build, which
takes HTTPS alone; a dev build also takes plain HTTP, for a server on
the developer's machine.

## Installation

```toml
[dependencies]
viso-net = "0.3"
# With WebTransport:
# viso-net = { version = "0.1", features = ["webtransport"] }
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
