//! Data channels in the browser: its `RTCDataChannel`, the messages kept
//! as they come for the app to take, and sending held back while the
//! channel holds more unsent than it should.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, Weak};
use std::task::{Context, Poll, Waker};

use js_sys::{Function, Uint8Array};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use super::{Tell, held, hold, lock};
use crate::{DataChannel, Delivery, Error, Message, Result};

#[wasm_bindgen]
extern "C" {
    type RTCDataChannel;
    #[wasm_bindgen(method, getter)]
    fn label(this: &RTCDataChannel) -> String;
    #[wasm_bindgen(method, getter)]
    fn ordered(this: &RTCDataChannel) -> bool;
    #[wasm_bindgen(method, getter, js_name = maxRetransmits)]
    fn max_retransmits(this: &RTCDataChannel) -> Option<u32>;
    #[wasm_bindgen(method, getter, js_name = maxPacketLifeTime)]
    fn max_packet_life_time(this: &RTCDataChannel) -> Option<u32>;
    #[wasm_bindgen(method, getter, js_name = readyState)]
    fn ready_state(this: &RTCDataChannel) -> String;
    #[wasm_bindgen(method, getter, js_name = bufferedAmount)]
    fn buffered_amount(this: &RTCDataChannel) -> f64;
    #[wasm_bindgen(method, catch, js_name = send)]
    fn send_text(this: &RTCDataChannel, text: &str) -> std::result::Result<(), JsValue>;
    #[wasm_bindgen(method, catch, js_name = send)]
    fn send_bytes(this: &RTCDataChannel, bytes: &Uint8Array) -> std::result::Result<(), JsValue>;
    #[wasm_bindgen(method)]
    fn close(this: &RTCDataChannel);
}

#[wasm_bindgen(module = "/src/web/rtc.js")]
extern "C" {
    #[wasm_bindgen(js_name = watchChannel)]
    fn watch_channel(channel: &JsValue, tell: &Function);
    #[wasm_bindgen(js_name = unwatchChannel)]
    fn unwatch_channel(channel: &JsValue);
}

/// Has the channel `channel` tell nothing more.
pub(super) fn unwatch(channel: &JsValue) {
    unwatch_channel(channel);
}

/// The unsent bytes past which sending waits: the script is told of room
/// once a quarter of them are left.
const HIGH: f64 = 1024.0 * 1024.0;

/// What a channel holds for the app.
pub(crate) struct Inner {
    label: String,
    delivery: Delivery,
    open: bool,
    closed: bool,
    inbox: VecDeque<Message>,
    receiver: Option<Waker>,
    senders: Vec<Waker>,
}

impl Inner {
    /// Marks it closed, gathering the wakers to wake.
    pub(super) fn shut(&mut self, wake: &mut Vec<Waker>) {
        self.closed = true;
        self.open = false;
        wake.append(&mut self.senders);
        wake.extend(self.receiver.take());
    }
}

fn wait_in(wakers: &mut Vec<Waker>, cx: &Context<'_>) {
    if !wakers.iter().any(|w| w.will_wake(cx.waker())) {
        wakers.push(cx.waker().clone());
    }
}

#[derive(Clone)]
pub(crate) struct Channel {
    key: u64,
    inner: Arc<Mutex<Inner>>,
}

impl Channel {
    /// Keeps `channel`, of the peer `peer`, hearing what comes of it.
    pub(super) fn watch(channel: JsValue, peer: u64) -> Channel {
        let raw: &RTCDataChannel = channel.unchecked_ref();
        let delivery = match (
            raw.ordered(),
            raw.max_retransmits(),
            raw.max_packet_life_time(),
        ) {
            (true, None, None) => Delivery::Ordered,
            (false, None, None) => Delivery::Unordered,
            _ => Delivery::Unreliable,
        };
        let state = raw.ready_state();
        let inner = Arc::new(Mutex::new(Inner {
            label: raw.label(),
            delivery,
            open: state == "open",
            closed: state == "closing" || state == "closed",
            inbox: VecDeque::new(),
            receiver: None,
            senders: Vec::new(),
        }));
        let heard = inner.clone();
        let tell = Tell::new(move |kind: String, value: JsValue| heard_of(&heard, &kind, value));
        watch_channel(&channel, tell.as_ref().unchecked_ref());
        let key = hold(channel, peer, Some(tell));
        Channel { key, inner }
    }

    pub(super) fn weak(&self) -> Weak<Mutex<Inner>> {
        Arc::downgrade(&self.inner)
    }

    pub(crate) fn label(&self) -> String {
        lock(&self.inner).label.clone()
    }

    pub(crate) fn delivery(&self) -> Delivery {
        lock(&self.inner).delivery
    }

    pub(crate) fn is_open(&self) -> bool {
        lock(&self.inner).open
    }

    pub(crate) fn poll_send(&self, message: &Message, cx: &mut Context<'_>) -> Poll<Result<()>> {
        let len = message.as_bytes().len();
        if len > DataChannel::MAX_MESSAGE {
            return Poll::Ready(Err(Error::TooLarge {
                len,
                max: DataChannel::MAX_MESSAGE,
            }));
        }
        {
            let mut inner = lock(&self.inner);
            if inner.closed {
                return Poll::Ready(Err(Error::ChannelClosed));
            }
            if !inner.open {
                wait_in(&mut inner.senders, cx);
                return Poll::Pending;
            }
        }
        let Some(channel) = held::<RTCDataChannel>(self.key) else {
            return Poll::Ready(Err(Error::ChannelClosed));
        };
        if channel.buffered_amount() > HIGH {
            wait_in(&mut lock(&self.inner).senders, cx);
            return Poll::Pending;
        }
        // A copy, which the browser takes where the module's memory is
        // shared between threads.
        let sent = match message {
            Message::Text(text) => channel.send_text(text),
            Message::Binary(bytes) => channel.send_bytes(&Uint8Array::from(&bytes[..])),
        };
        Poll::Ready(sent.map_err(|_| Error::ChannelClosed))
    }

    pub(crate) fn poll_receive(&self, cx: &mut Context<'_>) -> Poll<Option<Message>> {
        let mut inner = lock(&self.inner);
        if let Some(message) = inner.inbox.pop_front() {
            return Poll::Ready(Some(message));
        }
        if inner.closed {
            return Poll::Ready(None);
        }
        inner.receiver = Some(cx.waker().clone());
        Poll::Pending
    }

    pub(crate) fn buffered(&self) -> usize {
        held::<RTCDataChannel>(self.key).map_or(0, |c| c.buffered_amount() as usize)
    }

    pub(crate) fn close(&self) {
        if let Some(channel) = held::<RTCDataChannel>(self.key) {
            channel.close();
        }
    }
}

/// What the script told of a channel.
fn heard_of(inner: &Mutex<Inner>, kind: &str, value: JsValue) {
    let mut wake = Vec::new();
    {
        let mut inner = lock(inner);
        match kind {
            "open" => {
                inner.open = !inner.closed;
                wake.append(&mut inner.senders);
            }
            "message" => {
                let message = match value.as_string() {
                    Some(text) => Message::Text(text),
                    None => Message::Binary(Uint8Array::new(&value).to_vec()),
                };
                inner.inbox.push_back(message);
                wake.extend(inner.receiver.take());
            }
            "room" => wake.append(&mut inner.senders),
            "close" => inner.shut(&mut wake),
            _ => {}
        }
    }
    wake.into_iter().for_each(Waker::wake);
}
