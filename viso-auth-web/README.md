# viso-auth-web

[![crates.io](https://img.shields.io/crates/v/viso-auth-web.svg)](https://crates.io/crates/viso-auth-web)
[![docs.rs](https://docs.rs/viso-auth-web/badge.svg)](https://docs.rs/viso-auth-web)
[![license](https://img.shields.io/crates/l/viso-auth-web.svg)](#license)

Rust abstractions for OS-provided web authentication sessions, commonly used for OAuth and SSO flows.

These sessions open a system-managed browser view while keeping your app active, then route the authentication redirect back to your app using a custom URL scheme.

## Why this exists

A common desktop OAuth/SSO pattern is to start a local HTTP server on `localhost:{port}` and use it as the redirect URL.

This does not work reliably on iOS. Opening the browser moves your app to the background, where its threads and socket connections may be suspended. As a result, the app can stop listening for the redirect and the login flow may hang.

OS-provided authentication sessions avoid this problem by keeping the flow integrated with your app.

## Platform behavior

Currently, this crate only supports iOS. Other platforms return `Error::Unsupported`.

On iOS, it uses `ASWebAuthenticationSession`, the system API for browser-based authentication flows.

Android could support a similar flow using Chrome Custom Tabs and an intent-based custom URL scheme such as `yourapp://login/...`.

Desktop platforms generally do not require this approach because normal multitasking allows the browser and app to remain active independently.

## Example

```rust,ignore
use viso_auth_web::AuthSession;

AuthSession::new(
    "https://example.com/oauth/authorize?...&redirect_uri=myapp%3A%2F%2Fcallback",
    "myapp",
)
.start(|result| {
    match result {
        Ok(url) => {
            // This `url` is something like "myapp://callback?code=..."
            // You can parse the OAuth/SSO code from the query URL (the part after `?`)
        }
        Err(err) => {
            // The user cancelled the login, or there was another error.
            eprintln!("Auth session failed: {err:?}");
        }
    }
})
.expect("must be called from the main UI thread");
```

## Installation

```toml
[dependencies]
viso-auth-web = "0.3"
```

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted
for inclusion in this crate by you, as defined in the Apache-2.0 license, shall
be dual licensed as above, without any additional terms or conditions.
