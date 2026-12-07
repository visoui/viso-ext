//! WebTransport in the browser: the page's own `WebTransport`. Its objects
//! stay on the page's thread, each by a key; what the app holds names them
//! by key and learns what they did through state any thread may poll. A
//! stream is read a chunk ahead only when the app asks, so one the app
//! reads slower holds the stream back as the browser's stream does. The
//! browser sends no header of the app's and tells no more of a session
//! refused than that it failed.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::future::{Future, poll_fn};
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};

use js_sys::{Array, Function, Object, Promise, Reflect, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::{JsFuture, spawn_local};

use super::Options;
use crate::clock::Instant;
use crate::{Error, Result, timer};

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_name = WebTransport)]
    type JsTransport;
    #[wasm_bindgen(constructor, js_class = "WebTransport", catch)]
    fn new(url: &str, options: &Object) -> std::result::Result<JsTransport, JsValue>;
    #[wasm_bindgen(method, getter)]
    fn ready(this: &JsTransport) -> Promise;
    #[wasm_bindgen(method, getter)]
    fn closed(this: &JsTransport) -> Promise;
    #[wasm_bindgen(method, getter)]
    fn datagrams(this: &JsTransport) -> JsValue;
    #[wasm_bindgen(method, getter = incomingBidirectionalStreams)]
    fn incoming_bidi(this: &JsTransport) -> ReadableStream;
    #[wasm_bindgen(method, getter = incomingUnidirectionalStreams)]
    fn incoming_uni(this: &JsTransport) -> ReadableStream;
    #[wasm_bindgen(method, js_name = createBidirectionalStream)]
    fn create_bidi(this: &JsTransport) -> Promise;
    #[wasm_bindgen(method, js_name = createUnidirectionalStream)]
    fn create_uni(this: &JsTransport) -> Promise;
    #[wasm_bindgen(method, catch, js_name = close)]
    fn close_with(this: &JsTransport, info: &Object) -> std::result::Result<(), JsValue>;

    type ReadableStream;
    #[wasm_bindgen(method, js_name = getReader)]
    fn reader(this: &ReadableStream) -> Reader;

    type Reader;
    #[wasm_bindgen(method)]
    fn read(this: &Reader) -> Promise;
    #[wasm_bindgen(method)]
    fn cancel(this: &Reader, reason: &JsValue) -> Promise;

    type WritableStream;
    #[wasm_bindgen(method, js_name = getWriter)]
    fn writer(this: &WritableStream) -> Writer;

    type Writer;
    #[wasm_bindgen(method)]
    fn write(this: &Writer, chunk: &JsValue) -> Promise;
    #[wasm_bindgen(method, js_name = close)]
    fn end(this: &Writer) -> Promise;
    #[wasm_bindgen(method)]
    fn abort(this: &Writer, reason: &JsValue) -> Promise;
}

/// A browser object an app's handle names.
enum Held {
    Transport(JsTransport),
    Reader(Reader),
    Writer { stream: JsValue, writer: Writer },
}

thread_local! {
    static HELD: RefCell<HashMap<u64, Held>> = RefCell::default();
}

fn hold(held: Held) -> u64 {
    static NEXT_KEY: AtomicU64 = AtomicU64::new(1);
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    HELD.with_borrow_mut(|all| all.insert(key, held));
    key
}

fn let_go(key: u64) -> Option<Held> {
    HELD.with_borrow_mut(|all| all.remove(&key))
}

fn transport(key: u64) -> Option<JsTransport> {
    HELD.with_borrow(|all| match all.get(&key) {
        Some(Held::Transport(transport)) => {
            Some(AsRef::<JsValue>::as_ref(transport).clone().unchecked_into())
        }
        _ => None,
    })
}

fn reader(key: u64) -> Option<Reader> {
    HELD.with_borrow(|all| match all.get(&key) {
        Some(Held::Reader(reader)) => {
            Some(AsRef::<JsValue>::as_ref(reader).clone().unchecked_into())
        }
        _ => None,
    })
}

fn writer(key: u64) -> Option<Writer> {
    HELD.with_borrow(|all| match all.get(&key) {
        Some(Held::Writer { writer, .. }) => {
            Some(AsRef::<JsValue>::as_ref(writer).clone().unchecked_into())
        }
        _ => None,
    })
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

fn field(object: &JsValue, name: &str) -> JsValue {
    Reflect::get(object, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn set(object: &Object, name: &str, value: &JsValue) {
    // An object of the page's own takes any key.
    let _ = Reflect::set(object, &JsValue::from_str(name), value);
}

fn text(object: &JsValue, name: &str) -> String {
    field(object, name).as_string().unwrap_or_default()
}

/// What the page answers once, polled from any thread.
struct Slot<T> {
    value: Option<T>,
    waker: Option<Waker>,
}

type Shared<T> = Arc<Mutex<Slot<T>>>;

fn slot<T>() -> Shared<T> {
    Arc::new(Mutex::new(Slot {
        value: None,
        waker: None,
    }))
}

fn fill<T>(slot: &Shared<T>, value: T) {
    let waker = {
        let mut slot = lock(slot);
        slot.value.get_or_insert(value);
        slot.waker.take()
    };
    if let Some(waker) = waker {
        waker.wake();
    }
}

fn poll_slot<T>(slot: &Shared<T>, cx: &mut Context<'_>) -> Poll<T> {
    let mut slot = lock(slot);
    match slot.value.take() {
        Some(value) => Poll::Ready(value),
        None => {
            slot.waker = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}

/// Runs `work` on the page's thread, answering through a future any
/// thread may await.
fn later<T: Send + 'static>(
    work: impl Future<Output = T> + 'static,
) -> impl Future<Output = T> + Send {
    let answer = slot();
    let filled = answer.clone();
    spawn_local(async move { fill(&filled, work.await) });
    poll_fn(move |cx| poll_slot(&answer, cx))
}

/// How a session ended: the code and reason it closed with, or why it
/// broke; set once the browser tells.
type Ending = Arc<Mutex<Option<std::result::Result<(u32, String), String>>>>;

/// What a stream or session failure the browser reports means: a stream
/// reset or stopped by its code; else the session's end, awaited where the
/// browser says the session ended but has not told how yet; else, while
/// the session lasts, the browser's own word.
async fn failure(error: JsValue, session: u64, ending: Ending) -> Error {
    match text(&error, "source").as_str() {
        "stream" => {
            return Error::Reset(field(&error, "streamErrorCode").as_f64().unwrap_or(0.0) as u32);
        }
        "session" => {
            if lock(&ending).is_none()
                && let Some(transport) = transport(session)
            {
                let closed = JsFuture::from(transport.closed()).await;
                settle(&ending, closed);
            }
        }
        _ => {}
    }
    match lock(&ending).clone() {
        Some(Ok((code, reason))) => Error::SessionClosed(code, reason),
        Some(Err(said)) => Error::Connect(said),
        None if transport(session).is_none() => Error::SessionClosed(0, String::new()),
        None => Error::Body(text(&error, "message")),
    }
}

fn settle(ending: &Ending, closed: std::result::Result<JsValue, JsValue>) {
    lock(ending).get_or_insert_with(|| match closed {
        Ok(info) => Ok((
            field(&info, "closeCode").as_f64().unwrap_or(0.0) as u32,
            text(&info, "reason"),
        )),
        Err(error) => Err(text(&error, "message")),
    });
}

/// What a browser reader has read ahead for the app: what came, and how
/// it ended.
struct Pull<T> {
    items: VecDeque<T>,
    end: Option<Result<()>>,
    reading: bool,
    waker: Option<Waker>,
}

type Pulled<T> = Arc<Mutex<Pull<T>>>;

fn pull<T>() -> Pulled<T> {
    Arc::new(Mutex::new(Pull {
        items: VecDeque::new(),
        end: None,
        reading: false,
        waker: None,
    }))
}

/// The next of what the reader under `key` reads, each made with `make`
/// on the page's thread; one read at a time, started only when asked, so
/// a future dropped loses nothing. `Ok(None)` once it ended, or once the
/// session closed where `clean` takes a closed session as an end.
fn poll_pull<T: Send + 'static>(
    key: u64,
    pulled: &Pulled<T>,
    session: (u64, &Ending),
    clean: bool,
    make: fn(JsValue, u64, &Ending) -> T,
    cx: &mut Context<'_>,
) -> Poll<Result<Option<T>>> {
    let mut pull = lock(pulled);
    if let Some(item) = pull.items.pop_front() {
        return Poll::Ready(Ok(Some(item)));
    }
    if let Some(end) = pull.end.take() {
        pull.end = Some(Ok(()));
        return Poll::Ready(end.map(|()| None));
    }
    pull.waker = Some(cx.waker().clone());
    if !pull.reading {
        pull.reading = true;
        let (pulled, ending) = (pulled.clone(), session.1.clone());
        let session = session.0;
        spawn_local(async move {
            let read = match reader(key) {
                Some(reader) => JsFuture::from(reader.read()).await,
                None => Ok(JsValue::UNDEFINED),
            };
            let (item, end) = match read {
                Ok(read) if field(&read, "done").is_falsy() && !read.is_undefined() => {
                    (Some(make(field(&read, "value"), session, &ending)), None)
                }
                Ok(_) => (None, Some(Ok(()))),
                Err(error) => match failure(error, session, ending).await {
                    Error::SessionClosed(..) if clean => (None, Some(Ok(()))),
                    error => (None, Some(Err(error))),
                },
            };
            let waker = {
                let mut pull = lock(&pulled);
                pull.items.extend(item);
                if pull.end.is_none() {
                    pull.end = end;
                }
                pull.reading = false;
                pull.waker.take()
            };
            if let Some(waker) = waker {
                waker.wake();
            }
        });
    }
    Poll::Pending
}

fn bytes(value: JsValue, _: u64, _: &Ending) -> Vec<u8> {
    Uint8Array::new(&value).to_vec()
}

fn bidi(value: JsValue, session: u64, ending: &Ending) -> (SendHalf, RecvHalf) {
    (
        SendHalf::new(field(&value, "writable"), session, ending),
        RecvHalf::new(field(&value, "readable"), session, ending),
    )
}

fn uni(value: JsValue, session: u64, ending: &Ending) -> RecvHalf {
    RecvHalf::new(value, session, ending)
}

/// A session opening; dropping it gives it up.
pub(crate) struct Connect {
    key: u64,
    answer: Shared<Result<Session>>,
    deadline: Option<timer::Key>,
    done: bool,
}

impl Future for Connect {
    type Output = Result<Session>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<Session>> {
        let done = poll_slot(&self.answer, cx);
        if done.is_ready() {
            self.done = true;
            if let Some(key) = self.deadline.take() {
                timer::cancel(key);
            }
        }
        done
    }
}

impl Drop for Connect {
    fn drop(&mut self) {
        if let Some(key) = self.deadline.take() {
            timer::cancel(key);
        }
        if !self.done {
            give_up(self.key);
        }
    }
}

/// Closes the transport under `key`, where it is still held.
fn give_up(key: u64) {
    if let Some(Held::Transport(transport)) = let_go(key) {
        let _ = transport.close_with(&Object::new());
    }
}

/// Opens a session as `options` say; the browser takes no header of the
/// app's.
pub(crate) fn connect(options: Options) -> Result<Connect> {
    if !Reflect::has(&js_sys::global(), &JsValue::from_str("WebTransport")).unwrap_or(false) {
        return Err(Error::Unsupported);
    }
    let init = Object::new();
    if !options.hashes.is_empty() {
        let hashes: Array = options
            .hashes
            .iter()
            .map(|hash| {
                let entry = Object::new();
                set(&entry, "algorithm", &JsValue::from_str("sha-256"));
                set(&entry, "value", &Uint8Array::from(&hash[..]));
                JsValue::from(entry)
            })
            .collect();
        set(&init, "serverCertificateHashes", &hashes);
    }
    let transport = JsTransport::new(&options.url, &init)
        .map_err(|error| Error::Url(text(&error, "message")))?;
    let (ready, closed) = (transport.ready(), transport.closed());
    let key = hold(Held::Transport(transport));
    let answer = slot();
    let ending: Ending = Arc::default();
    spawn_local({
        let ending = ending.clone();
        async move { settle(&ending, JsFuture::from(closed).await) }
    });
    spawn_local({
        let answer = answer.clone();
        async move {
            let opened = match JsFuture::from(ready).await {
                Ok(_) => Session::new(key, ending),
                Err(error) => Err(Error::Connect(text(&error, "message"))),
            };
            fill(&answer, opened);
        }
    });
    let deadline = options.timeout.map(|timeout| {
        let answer = answer.clone();
        timer::at(Instant::now() + timeout, move || {
            fill(&answer, Err(Error::Timeout));
            give_up(key);
        })
    });
    Ok(Connect {
        key,
        answer,
        deadline,
        done: false,
    })
}

/// An open session.
pub(crate) struct Session {
    key: u64,
    ending: Ending,
    bidi: (u64, Pulled<(SendHalf, RecvHalf)>),
    uni: (u64, Pulled<RecvHalf>),
    datagrams: (u64, Pulled<Vec<u8>>),
    /// The datagrams' writer, and the largest the browser sends.
    datagram_writer: u64,
    max_datagram: Option<usize>,
}

impl Session {
    fn new(key: u64, ending: Ending) -> Result<Session> {
        let transport = transport(key).ok_or(Error::Cancelled)?;
        let datagrams = transport.datagrams();
        let readable: ReadableStream = field(&datagrams, "readable").unchecked_into();
        let create = field(&datagrams, "createWritable");
        let writable: WritableStream = match create.dyn_ref::<Function>() {
            Some(create) => create.call0(&datagrams).unwrap_or(JsValue::UNDEFINED),
            None => field(&datagrams, "writable"),
        }
        .unchecked_into();
        let writer = writable.writer();
        Ok(Session {
            key,
            ending,
            bidi: (
                hold(Held::Reader(transport.incoming_bidi().reader())),
                pull(),
            ),
            uni: (
                hold(Held::Reader(transport.incoming_uni().reader())),
                pull(),
            ),
            datagrams: (hold(Held::Reader(readable.reader())), pull()),
            datagram_writer: hold(Held::Writer {
                stream: writable.into(),
                writer,
            }),
            max_datagram: field(&datagrams, "maxDatagramSize")
                .as_f64()
                .map(|size| size as usize),
        })
    }

    pub(crate) async fn open_bi(&self) -> Result<(SendHalf, RecvHalf)> {
        let (key, ending) = (self.key, self.ending.clone());
        later(async move {
            let transport = transport(key).ok_or(Error::SessionClosed(0, String::new()))?;
            match JsFuture::from(transport.create_bidi()).await {
                Ok(stream) => Ok(bidi(stream, key, &ending)),
                Err(error) => Err(failure(error, key, ending).await),
            }
        })
        .await
    }

    pub(crate) async fn open_uni(&self) -> Result<SendHalf> {
        let (key, ending) = (self.key, self.ending.clone());
        later(async move {
            let transport = transport(key).ok_or(Error::SessionClosed(0, String::new()))?;
            match JsFuture::from(transport.create_uni()).await {
                Ok(stream) => Ok(SendHalf::new(stream, key, &ending)),
                Err(error) => Err(failure(error, key, ending).await),
            }
        })
        .await
    }

    pub(crate) async fn accept_bi(&self) -> Result<Option<(SendHalf, RecvHalf)>> {
        let (reader, pulled) = &self.bidi;
        poll_fn(|cx| poll_pull(*reader, pulled, (self.key, &self.ending), true, bidi, cx)).await
    }

    pub(crate) async fn accept_uni(&self) -> Result<Option<RecvHalf>> {
        let (reader, pulled) = &self.uni;
        poll_fn(|cx| poll_pull(*reader, pulled, (self.key, &self.ending), true, uni, cx)).await
    }

    pub(crate) fn send_datagram(&self, payload: &[u8]) -> Result<()> {
        if let Some(closed) = lock(&self.ending).clone() {
            return Err(match closed {
                Ok((code, reason)) => Error::SessionClosed(code, reason),
                Err(said) => Error::Connect(said),
            });
        }
        if self.max_datagram.is_some_and(|max| payload.len() > max) {
            return Err(Error::Body(format!(
                "a datagram of {} bytes is more than the path takes",
                payload.len()
            )));
        }
        let (key, payload) = (self.datagram_writer, Uint8Array::from(payload));
        spawn_local(async move {
            if let Some(writer) = writer(key) {
                // A datagram is sent or lost; the browser tells nothing else.
                let _ = JsFuture::from(writer.write(&payload)).await;
            }
        });
        Ok(())
    }

    pub(crate) async fn receive_datagram(&self) -> Result<Option<Vec<u8>>> {
        let (reader, pulled) = &self.datagrams;
        poll_fn(|cx| poll_pull(*reader, pulled, (self.key, &self.ending), true, bytes, cx)).await
    }

    pub(crate) fn max_datagram_size(&self) -> Option<usize> {
        self.max_datagram
    }

    pub(crate) fn closed(&self) -> Option<(u32, String)> {
        lock(&self.ending).clone().and_then(|ended| ended.ok())
    }

    pub(crate) async fn close(&self, code: u32, reason: &str) -> Result<()> {
        let (key, ending, reason) = (self.key, self.ending.clone(), reason.to_owned());
        later(async move {
            let Some(transport) = transport(key) else {
                return Ok(());
            };
            let info = Object::new();
            set(&info, "closeCode", &JsValue::from(code));
            set(&info, "reason", &JsValue::from_str(&reason));
            let _ = transport.close_with(&info);
            settle(&ending, JsFuture::from(transport.closed()).await);
            Ok(())
        })
        .await
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for key in [
            self.bidi.0,
            self.uni.0,
            self.datagrams.0,
            self.datagram_writer,
        ] {
            let_go(key);
        }
        give_up(self.key);
    }
}

/// A stream's sending side.
pub(crate) struct SendHalf {
    key: u64,
    session: u64,
    ending: Ending,
    done: bool,
}

impl SendHalf {
    fn new(stream: JsValue, session: u64, ending: &Ending) -> SendHalf {
        let writer = stream.unchecked_ref::<WritableStream>().writer();
        SendHalf {
            key: hold(Held::Writer { stream, writer }),
            session,
            ending: ending.clone(),
            done: false,
        }
    }

    pub(crate) async fn write(&mut self, bytes: &[u8]) -> Result<()> {
        let (key, session, ending) = (self.key, self.session, self.ending.clone());
        let chunk = Uint8Array::from(bytes);
        later(async move {
            let writer =
                writer(key).ok_or(Error::Body("the stream was finished or reset".into()))?;
            match JsFuture::from(writer.write(&chunk)).await {
                Ok(_) => Ok(()),
                Err(error) => Err(failure(error, session, ending).await),
            }
        })
        .await
    }

    pub(crate) fn finish(mut self) -> Result<()> {
        self.done = true;
        match let_go(self.key) {
            Some(Held::Writer { writer, .. }) => {
                let _ = writer.end();
                Ok(())
            }
            _ => Err(Error::Body("the stream was finished or reset".into())),
        }
    }

    pub(crate) fn reset(mut self, code: u32) {
        self.done = true;
        if let Some(Held::Writer { writer, .. }) = let_go(self.key) {
            let _ = writer.abort(&stream_error(code));
        }
    }

    pub(crate) fn set_priority(&self, priority: i32) {
        HELD.with_borrow(|all| {
            if let Some(Held::Writer { stream, .. }) = all.get(&self.key) {
                let _ = Reflect::set(
                    stream,
                    &JsValue::from_str("sendOrder"),
                    &JsValue::from(priority),
                );
            }
        });
    }
}

impl Drop for SendHalf {
    fn drop(&mut self) {
        if !self.done
            && let Some(Held::Writer { writer, .. }) = let_go(self.key)
        {
            let _ = writer.end();
        }
    }
}

/// What a stream is reset or stopped with: a `WebTransportError` with
/// `code`, where the browser makes one.
fn stream_error(code: u32) -> JsValue {
    let make = field(&js_sys::global(), "WebTransportError");
    let Some(make) = make.dyn_ref::<Function>() else {
        return JsValue::UNDEFINED;
    };
    let options = Object::new();
    set(&options, "streamErrorCode", &JsValue::from(code));
    let args: Array = [JsValue::from_str(""), options.into()]
        .into_iter()
        .collect();
    Reflect::construct(make, &args).unwrap_or(JsValue::UNDEFINED)
}

/// A stream's receiving side.
pub(crate) struct RecvHalf {
    key: u64,
    session: u64,
    ending: Ending,
    pulled: Pulled<Vec<u8>>,
    /// What the last chunk had past what a read took.
    left: Vec<u8>,
    done: bool,
}

impl RecvHalf {
    fn new(stream: JsValue, session: u64, ending: &Ending) -> RecvHalf {
        let reader = stream.unchecked_ref::<ReadableStream>().reader();
        RecvHalf {
            key: hold(Held::Reader(reader)),
            session,
            ending: ending.clone(),
            pulled: pull(),
            left: Vec::new(),
            done: false,
        }
    }

    async fn next(&mut self) -> Result<Option<Vec<u8>>> {
        if !self.left.is_empty() {
            return Ok(Some(std::mem::take(&mut self.left)));
        }
        let (key, session) = (self.key, self.session);
        let chunk =
            poll_fn(|cx| poll_pull(key, &self.pulled, (session, &self.ending), false, bytes, cx))
                .await;
        if matches!(chunk, Ok(None)) {
            self.done = true;
        }
        chunk
    }

    pub(crate) async fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>> {
        loop {
            let Some(mut chunk) = self.next().await? else {
                return Ok(None);
            };
            if chunk.is_empty() || buf.is_empty() {
                continue;
            }
            let taken = chunk.len().min(buf.len());
            buf[..taken].copy_from_slice(&chunk[..taken]);
            self.left = chunk.split_off(taken);
            return Ok(Some(taken));
        }
    }

    pub(crate) async fn read_chunk(&mut self) -> Result<Option<Vec<u8>>> {
        self.next().await
    }

    pub(crate) async fn read_to_end(mut self, limit: usize) -> Result<Vec<u8>> {
        let mut all = Vec::new();
        while let Some(chunk) = self.next().await? {
            if all.len() + chunk.len() > limit {
                return Err(Error::Body(format!(
                    "the stream is longer than {limit} bytes"
                )));
            }
            all.extend_from_slice(&chunk);
        }
        Ok(all)
    }

    pub(crate) fn stop(mut self, code: u32) {
        self.done = true;
        if let Some(Held::Reader(reader)) = let_go(self.key) {
            let _ = reader.cancel(&stream_error(code));
        }
    }
}

impl Drop for RecvHalf {
    fn drop(&mut self) {
        if let Some(Held::Reader(reader)) = let_go(self.key)
            && !self.done
        {
            let _ = reader.cancel(&stream_error(0));
        }
    }
}
