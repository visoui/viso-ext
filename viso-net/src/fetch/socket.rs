//! WebSocket in the browser: `WebSocketStream` where the browser has it,
//! its messages read only while the app keeps up, else `WebSocket`, which
//! hands each message over as it comes. The browser sends no header of the
//! app's, keeps its own pings, and tells no more of a socket refused than
//! that it failed; a close code the page may not send closes it as normal.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use super::{Gate, ReadableStream, Reader, flow, let_through, set};
use crate::{Channel, Error, Link, Message, Request, Sent};

#[wasm_bindgen]
extern "C" {
    type WebSocket;
    #[wasm_bindgen(constructor, catch)]
    fn new(url: &str, protocols: &Array) -> Result<WebSocket, JsValue>;
    #[wasm_bindgen(method, setter = binaryType)]
    fn set_binary_type(this: &WebSocket, kind: &str);
    #[wasm_bindgen(method, getter)]
    fn protocol(this: &WebSocket) -> String;
    #[wasm_bindgen(method, setter)]
    fn set_onopen(this: &WebSocket, f: Option<&Function>);
    #[wasm_bindgen(method, setter)]
    fn set_onmessage(this: &WebSocket, f: Option<&Function>);
    #[wasm_bindgen(method, setter)]
    fn set_onclose(this: &WebSocket, f: Option<&Function>);
    #[wasm_bindgen(method, catch, js_name = send)]
    fn send_text(this: &WebSocket, text: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = send)]
    fn send_bytes(this: &WebSocket, bytes: &Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = close)]
    fn close_with(this: &WebSocket, code: u16, reason: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(method, js_name = close)]
    fn close_now(this: &WebSocket);

    type WebSocketStream;
    #[wasm_bindgen(constructor, catch)]
    fn new(url: &str, options: &Object) -> Result<WebSocketStream, JsValue>;
    #[wasm_bindgen(method, getter)]
    fn opened(this: &WebSocketStream) -> Promise;
    #[wasm_bindgen(method, getter)]
    fn closed(this: &WebSocketStream) -> Promise;
    #[wasm_bindgen(method, catch, js_name = close)]
    fn close_with(this: &WebSocketStream, options: &Object) -> Result<(), JsValue>;

    type WritableStream;
    #[wasm_bindgen(method, js_name = getWriter)]
    fn writer(this: &WritableStream) -> Writer;

    type Writer;
    #[wasm_bindgen(method)]
    fn write(this: &Writer, chunk: &JsValue) -> Promise;
}

/// A socket's browser objects, kept on the page's thread.
enum Open {
    Classic {
        socket: WebSocket,
        /// The handlers, kept as long as the socket.
        _handlers: Vec<Closure<dyn FnMut(JsValue)>>,
    },
    Stream {
        stream: WebSocketStream,
        writer: Option<Writer>,
    },
}

thread_local! {
    /// Each socket by key: what reaches it names it by its key alone.
    static SOCKETS: RefCell<HashMap<u64, Open>> = RefCell::default();
}

/// The socket's end its channel holds.
struct WebLink {
    key: u64,
    gate: Arc<Mutex<Gate>>,
}

/// A code the page may send: 1000, or one of the app's own.
fn sendable(code: u16) -> bool {
    code == 1000 || (3000..=4999).contains(&code)
}

impl Link for WebLink {
    fn send(&self, message: Message, sent: Sent) {
        let written = SOCKETS.with_borrow(|sockets| match sockets.get(&self.key) {
            Some(Open::Classic { socket, .. }) => Some(Ok(match &message {
                Message::Text(text) => socket.send_text(text),
                Message::Binary(bytes) => socket.send_bytes(&Uint8Array::from(&bytes[..])),
            })),
            Some(Open::Stream {
                writer: Some(writer),
                ..
            }) => Some(Err(writer.write(&match &message {
                Message::Text(text) => JsValue::from_str(text),
                Message::Binary(bytes) => Uint8Array::from(&bytes[..]).into(),
            }))),
            _ => None,
        });
        match written {
            // Taken into the browser's buffer.
            Some(Ok(done)) => sent(done.map_err(|e| Error::Platform(format!("{e:?}")))),
            Some(Err(writing)) => spawn_local(async move {
                sent(
                    JsFuture::from(writing)
                        .await
                        .map(|_| ())
                        .map_err(|_| Error::Closed(1006, String::new())),
                )
            }),
            None => sent(Err(Error::Closed(1006, String::new()))),
        }
    }

    fn close(&self, code: u16, reason: &str) {
        SOCKETS.with_borrow(|sockets| match sockets.get(&self.key) {
            Some(Open::Classic { socket, .. }) => {
                if !sendable(code) || socket.close_with(code, reason).is_err() {
                    socket.close_now();
                }
            }
            Some(Open::Stream { stream, .. }) => {
                let options = Object::new();
                if sendable(code) {
                    set(&options, "closeCode", &JsValue::from(code));
                    set(&options, "reason", &JsValue::from_str(reason));
                }
                if stream.close_with(&options).is_err() {
                    let _ = stream.close_with(&Object::new());
                }
            }
            None => {}
        });
        flow(&self.gate, true, true);
    }

    fn flow(&self, go: bool) {
        flow(&self.gate, go, false);
    }
}

/// A field of a browser object, as a number.
fn number(object: &JsValue, name: &str) -> Option<f64> {
    Reflect::get(object, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.as_f64())
}

/// A field of a browser object, as text.
fn text(object: &JsValue, name: &str) -> String {
    Reflect::get(object, &JsValue::from_str(name))
        .ok()
        .and_then(|v| v.as_string())
        .unwrap_or_default()
}

/// A message as the browser hands it over.
fn message(data: JsValue) -> Message {
    match data.as_string() {
        Some(text) => Message::Text(text),
        None => Message::Binary(Uint8Array::new(&data).to_vec()),
    }
}

/// Opens a WebSocket to `request`'s URL, offering `protocols`.
pub(super) fn connect(request: &Request, protocols: &[String], channel: Arc<Channel>) {
    static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    let gate = Arc::new(Mutex::new(Gate::default()));
    let offered: Array = protocols.iter().map(|p| JsValue::from_str(p)).collect();
    channel.link(Arc::new(WebLink {
        key,
        gate: gate.clone(),
    }));
    let streams =
        Reflect::has(&js_sys::global(), &JsValue::from_str("WebSocketStream")).unwrap_or(false);
    let opened = if streams {
        stream(&request.url, &offered, key, Arc::downgrade(&channel), gate)
    } else {
        classic(&request.url, &offered, key, Arc::downgrade(&channel))
    };
    if let Err(error) = opened {
        channel.fail(Error::Url(text(&error, "message")));
    }
}

fn classic(url: &str, offered: &Array, key: u64, channel: Weak<Channel>) -> Result<(), JsValue> {
    let socket = WebSocket::new(url, offered)?;
    socket.set_binary_type("arraybuffer");
    let on_open = Closure::<dyn FnMut(JsValue)>::new({
        let channel = channel.clone();
        move |_| {
            let protocol = SOCKETS.with_borrow(|sockets| match sockets.get(&key) {
                Some(Open::Classic { socket, .. }) => Some(socket.protocol()),
                _ => None,
            });
            if let Some(channel) = channel.upgrade() {
                channel.opened(protocol.filter(|p| !p.is_empty()));
            }
        }
    });
    let on_message = Closure::<dyn FnMut(JsValue)>::new({
        let channel = channel.clone();
        move |event: JsValue| {
            if let (Some(channel), Ok(data)) = (
                channel.upgrade(),
                Reflect::get(&event, &JsValue::from_str("data")),
            ) {
                channel.receive(message(data));
            }
        }
    });
    let on_close = Closure::<dyn FnMut(JsValue)>::new(move |event: JsValue| {
        // Dropped once this returns, its handlers with it.
        let gone = SOCKETS.with_borrow_mut(|sockets| sockets.remove(&key));
        let Some(channel) = channel.upgrade() else {
            return;
        };
        let code = number(&event, "code").unwrap_or(1006.0) as u16;
        let clean =
            Reflect::get(&event, &JsValue::from_str("wasClean")).is_ok_and(|v| v.is_truthy());
        match code {
            1006 if !clean => {
                channel.fail(Error::Connect("the socket could not open, or broke".into()))
            }
            code => channel.closed(code, text(&event, "reason")),
        }
        if let Some(gone) = gone {
            spawn_local(async move { drop(gone) });
        }
    });
    socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
    socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
    socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
    SOCKETS.with_borrow_mut(|sockets| {
        sockets.insert(
            key,
            Open::Classic {
                socket,
                _handlers: vec![on_open, on_message, on_close],
            },
        )
    });
    Ok(())
}

fn stream(
    url: &str,
    offered: &Array,
    key: u64,
    channel: Weak<Channel>,
    at: Arc<Mutex<Gate>>,
) -> Result<(), JsValue> {
    let options = Object::new();
    set(&options, "protocols", offered);
    let stream = WebSocketStream::new(url, &options)?;
    let (opened, closed) = (stream.opened(), stream.closed());
    SOCKETS.with_borrow_mut(|sockets| {
        sockets.insert(
            key,
            Open::Stream {
                stream,
                writer: None,
            },
        )
    });
    spawn_local(async move {
        let ended = run(opened, key, &channel, &at).await;
        let closed = JsFuture::from(closed).await;
        SOCKETS.with_borrow_mut(|sockets| sockets.remove(&key));
        let Some(channel) = channel.upgrade() else {
            return;
        };
        match (ended, closed) {
            (Err(error), _) => channel.fail(error),
            (Ok(()), Ok(info)) => channel.closed(
                number(&info, "closeCode").map_or(1005, |c| c as u16),
                text(&info, "reason"),
            ),
            (Ok(()), Err(_)) => channel.fail(Error::Closed(1006, String::new())),
        }
    });
    Ok(())
}

/// Opens the stream, then reads it while the app keeps up, until it ends.
async fn run(
    opened: Promise,
    key: u64,
    channel: &Weak<Channel>,
    at: &Mutex<Gate>,
) -> Result<(), Error> {
    let open = JsFuture::from(opened)
        .await
        .map_err(|_| Error::Connect("the socket could not open".into()))?;
    let field = |name| Reflect::get(&open, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED);
    let readable: ReadableStream = field("readable").unchecked_into();
    let writable: WritableStream = field("writable").unchecked_into();
    SOCKETS.with_borrow_mut(|sockets| {
        if let Some(Open::Stream { writer, .. }) = sockets.get_mut(&key) {
            *writer = Some(writable.writer());
        }
    });
    let protocol = field("protocol").as_string().filter(|p| !p.is_empty());
    match channel.upgrade() {
        Some(channel) => channel.opened(protocol),
        None => return Ok(()),
    }
    let reader: Reader = readable.reader();
    loop {
        let_through(at).await;
        let Ok(read) = JsFuture::from(reader.read()).await else {
            return Ok(());
        };
        if Reflect::get(&read, &JsValue::from_str("done")).map_or(true, |d| d.is_truthy()) {
            return Ok(());
        }
        let Some(channel) = channel.upgrade() else {
            return Ok(());
        };
        if let Ok(data) = Reflect::get(&read, &JsValue::from_str("value")) {
            channel.receive(message(data));
        }
    }
}
