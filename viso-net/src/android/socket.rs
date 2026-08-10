//! WebSocket on Android: the crate speaks the protocol — the opening
//! handshake, frames masked as a client masks them, pings answered, the
//! close — over a connection the Java half opens through the system's TLS
//! and certificates. Its bytes come on the Java thread reading them, which
//! waits while the app reads slower; frames go out in order on another.

use std::collections::{HashMap, VecDeque};
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

use jni_sys::{
    JNI_OK, JNIEnv, jboolean, jbyteArray, jclass, jint, jlong, jobject, jsize, jstring, jvalue,
};

use super::{
    CANCELLED, CONNECT, DONE, NEXT_KEY, TIMEOUT, TLS, URL, attached, clear, java, java_string,
    rust_string,
};
use crate::clock::Instant;
use crate::frames::{
    BINARY, CLOSE, CONTINUATION, PING, PONG, TEXT, close_payload, frame, next_frame, opening,
    target,
};
use crate::hold::Hold;
use crate::{Channel, Error, Link, Message, Request, Sent, timer};

/// How long a close the app began waits for the server's.
const CLOSING: Duration = Duration::from_secs(5);

enum Phase {
    /// The handshake sent; the answer must carry `accept`.
    Opening {
        accept: String,
    },
    Open,
    Ended,
}

struct State {
    phase: Phase,
    /// What came and is not yet a whole frame, and the message so far.
    incoming: Vec<u8>,
    message: Vec<u8>,
    kind: u8,
    /// The Java connection, a global reference.
    connection: jobject,
    /// Each frame written, in order: what to call once it went.
    pending: VecDeque<Option<Sent>>,
    /// Whether a close went, the app's own or the answer to the server's.
    close_sent: bool,
}

// SAFETY: the connection is a global reference, usable on any thread.
unsafe impl Send for State {}

/// A socket the Java half carries.
struct Socket {
    key: i64,
    channel: Weak<Channel>,
    hold: Hold,
    state: Mutex<State>,
}

impl Socket {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Writes `bytes` as the next frame. The lock is held across the call,
    /// so frames and their callbacks keep one order; the Java side only
    /// queues the frame.
    fn write(
        &self,
        state: &mut State,
        bytes: &[u8],
        sent: Option<Sent>,
    ) -> Result<(), Option<Sent>> {
        let Some(java) = java() else {
            return Err(sent);
        };
        if state.connection.is_null() || matches!(state.phase, Phase::Ended) {
            return Err(sent);
        }
        let Some(env) = attached(java.vm) else {
            return Err(sent);
        };
        // SAFETY: this thread's environment; a local array made, filled with
        // `bytes` and freed after the call of the static `socketSend`.
        let sent_ok = unsafe {
            let array = env_call!(env, NewByteArray, bytes.len() as jsize);
            if array.is_null() {
                clear(env);
                false
            } else {
                env_call!(
                    env,
                    SetByteArrayRegion,
                    array,
                    0,
                    bytes.len() as jsize,
                    bytes.as_ptr().cast()
                );
                env_call!(
                    env,
                    CallStaticVoidMethodA,
                    java.class,
                    java.socket_send,
                    [
                        jvalue {
                            l: state.connection
                        },
                        jvalue { l: array }
                    ]
                    .as_ptr()
                );
                let ok = clear(env);
                env_call!(env, DeleteLocalRef, array);
                ok
            }
        };
        if !sent_ok {
            return Err(sent);
        }
        state.pending.push_back(sent);
        Ok(())
    }

    /// Closes the Java connection at once.
    fn abort(&self) {
        self.hold.give_up();
        let connection = self.state().connection;
        if let (Some(java), false) = (java(), connection.is_null())
            && let Some(env) = attached(java.vm)
        {
            // SAFETY: a call of the static `socketClose` with the live
            // connection, released only once the Java side is done with it.
            unsafe {
                env_call!(
                    env,
                    CallStaticVoidMethodA,
                    java.class,
                    java.socket_close,
                    [jvalue { l: connection }].as_ptr()
                );
                clear(env);
            }
        }
    }

    /// Bytes came: the answer to the handshake, then frames. Whether to
    /// read on.
    fn came(&self, bytes: &[u8]) -> bool {
        let Some(channel) = self.channel.upgrade() else {
            return false;
        };
        let mut state = self.state();
        state.incoming.extend_from_slice(bytes);
        if let Phase::Opening { accept } = &state.phase {
            let Some(end) = state.incoming.windows(4).position(|w| w == b"\r\n\r\n") else {
                return state.incoming.len() < 64 * 1024;
            };
            let head = String::from_utf8_lossy(&state.incoming[..end]).into_owned();
            let opened = crate::frames::answer(&head, accept);
            state.incoming.drain(..end + 4);
            match opened {
                Ok(protocol) => {
                    state.phase = Phase::Open;
                    drop(state);
                    // Open before any message is told.
                    channel.opened(protocol);
                    state = self.state();
                }
                Err(error) => {
                    state.phase = Phase::Ended;
                    drop(state);
                    channel.fail(error);
                    return false;
                }
            }
        }
        loop {
            match next_frame(&mut state.incoming) {
                Err(error) => {
                    state.phase = Phase::Ended;
                    drop(state);
                    channel.fail(error);
                    return false;
                }
                Ok(None) => break,
                Ok(Some((fin, opcode, payload))) => match opcode {
                    TEXT | BINARY | CONTINUATION => {
                        if opcode != CONTINUATION {
                            state.kind = opcode;
                            state.message.clear();
                        }
                        state.message.extend_from_slice(&payload);
                        if fin {
                            let bytes = std::mem::take(&mut state.message);
                            let message = if state.kind == TEXT {
                                Message::Text(String::from_utf8(bytes).unwrap_or_else(|e| {
                                    String::from_utf8_lossy(e.as_bytes()).into_owned()
                                }))
                            } else {
                                Message::Binary(bytes)
                            };
                            drop(state);
                            channel.receive(message);
                            state = self.state();
                        }
                    }
                    PING => {
                        let _ = self.write(&mut state, &frame(PONG, &payload), None);
                    }
                    CLOSE => {
                        let (code, reason) = match payload.as_slice() {
                            [high, low, reason @ ..] => (
                                u16::from_be_bytes([*high, *low]),
                                String::from_utf8_lossy(reason).into_owned(),
                            ),
                            _ => (1005, String::new()),
                        };
                        if !std::mem::replace(&mut state.close_sent, true) {
                            let echo = if code == 1005 {
                                Vec::new()
                            } else {
                                code.to_be_bytes().to_vec()
                            };
                            let _ = self.write(&mut state, &frame(CLOSE, &echo), None);
                        }
                        state.phase = Phase::Ended;
                        drop(state);
                        channel.closed(code, reason);
                        // The Java side closes once the answer went.
                        return false;
                    }
                    _ => {}
                },
            }
        }
        drop(state);
        self.hold.wait() && !channel.is_done()
    }

    /// The Java connection ended, as `error` says, if it did not close.
    fn ended(&self, error: Option<Error>) {
        let (pending, connection, close_sent) = {
            let mut state = self.state();
            state.phase = Phase::Ended;
            let connection = std::mem::replace(&mut state.connection, ptr::null_mut());
            (
                std::mem::take(&mut state.pending),
                connection,
                state.close_sent,
            )
        };
        for sent in pending.into_iter().flatten() {
            sent(Err(Error::Closed(1006, String::new())));
        }
        if let (Some(java), false) = (java(), connection.is_null())
            && let Some(env) = attached(java.vm)
        {
            // SAFETY: the global reference, taken from the state, freed once.
            unsafe { env_call!(env, DeleteGlobalRef, connection) };
        }
        if let Some(channel) = self.channel.upgrade() {
            match error {
                // The connection went once the app's close did.
                _ if close_sent => channel.closed(1005, String::new()),
                Some(error) => channel.fail(error),
                None => channel.fail(Error::Closed(1006, String::new())),
            }
        }
    }
}

impl Link for Socket {
    fn send(&self, message: Message, sent: Sent) {
        let bytes = match &message {
            Message::Text(text) => frame(TEXT, text.as_bytes()),
            Message::Binary(bytes) => frame(BINARY, bytes),
        };
        let refused = {
            let mut state = self.state();
            if state.close_sent {
                Some(sent)
            } else {
                self.write(&mut state, &bytes, Some(sent)).err().flatten()
            }
        };
        if let Some(sent) = refused {
            sent(Err(Error::Closed(1006, String::new())));
        }
    }

    fn close(&self, code: u16, reason: &str) {
        let sent = {
            let mut state = self.state();
            match state.phase {
                Phase::Open if !state.close_sent => {
                    state.close_sent = true;
                    let bytes = frame(CLOSE, &close_payload(code, reason));
                    self.write(&mut state, &bytes, None).is_ok()
                }
                Phase::Ended => return,
                // Given up opening, or the close went.
                _ => false,
            }
        };
        if !sent {
            return self.abort();
        }
        // The connection closed should the server not answer.
        let key = self.key;
        timer::at(Instant::now() + CLOSING, move || {
            if let Some(socket) = socket(key) {
                socket.abort();
            }
        });
    }

    fn flow(&self, go: bool) {
        self.hold.flow(go);
    }

    fn ping(&self) {
        let mut state = self.state();
        if matches!(state.phase, Phase::Open) && !state.close_sent {
            let _ = self.write(&mut state, &frame(PING, &[]), None);
        }
    }
}

static SOCKETS: Mutex<Option<HashMap<i64, Arc<Socket>>>> = Mutex::new(None);

fn sockets() -> MutexGuard<'static, Option<HashMap<i64, Arc<Socket>>>> {
    SOCKETS.lock().unwrap_or_else(|e| e.into_inner())
}

fn socket(key: i64) -> Option<Arc<Socket>> {
    sockets().as_ref()?.get(&key).cloned()
}

/// `VisoNet.nativeSocketData`: bytes came; waits while the app reads
/// slower, and answers whether to read on.
pub(super) extern "system" fn native_socket_data(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    data: jbyteArray,
    length: jint,
) -> jboolean {
    let Some(socket) = socket(key) else {
        return false;
    };
    let length = length.max(0) as usize;
    let mut bytes = vec![0u8; length];
    // SAFETY: the Java thread's environment; `length` bytes of the array
    // are copied into a buffer of that length.
    unsafe {
        env_call!(
            env,
            GetByteArrayRegion,
            data,
            0,
            length as jsize,
            bytes.as_mut_ptr().cast()
        );
    }
    socket.came(&bytes)
}

/// `VisoNet.nativeSocketSent`: the next frame went.
pub(super) extern "system" fn native_socket_sent(_env: *mut JNIEnv, _class: jclass, key: jlong) {
    let sent = socket(key).and_then(|socket| socket.state().pending.pop_front().flatten());
    if let Some(sent) = sent {
        sent(Ok(()));
    }
}

/// `VisoNet.nativeSocketDone`: the connection ended, as `kind` says.
pub(super) extern "system" fn native_socket_done(
    env: *mut JNIEnv,
    _class: jclass,
    key: jlong,
    kind: jint,
    said: jstring,
) {
    let Some(socket) = sockets().as_mut().and_then(|s| s.remove(&key)) else {
        return;
    };
    // SAFETY: the Java thread's environment; `said` is null or a string.
    let said = unsafe { rust_string(env, said) };
    socket.ended(match kind {
        DONE => None,
        CANCELLED => Some(Error::Cancelled),
        URL => Some(Error::Url(said)),
        CONNECT => Some(Error::Connect(said)),
        TLS => Some(Error::Tls(said)),
        TIMEOUT => Some(Error::Timeout),
        _ => Some(Error::Platform(said)),
    });
}

/// Opens a WebSocket to `request`'s URL, offering `protocols`.
pub(super) fn connect(request: &Request, protocols: &[String], channel: Arc<Channel>) {
    let Some((java, env)) = java().and_then(|java| Some((java, attached(java.vm)?))) else {
        return channel.fail(Error::Unsupported);
    };
    let target = match target(&request.url) {
        Ok(target) => target,
        Err(error) => return channel.fail(error),
    };
    let key = NEXT_KEY.fetch_add(1, Ordering::Relaxed);
    // SAFETY: this thread's environment, inside a local frame popped
    // after; the static methods called with arguments of their types, the
    // connection kept as a global reference.
    let started = unsafe {
        if env_call!(env, PushLocalFrame, 16) != JNI_OK {
            return channel.fail(Error::Platform("the socket could not start".into()));
        }
        let http = format!(
            "{}://{}{}",
            if target.secure { "https" } else { "http" },
            target.authority,
            target.path
        );
        let cookies = env_call!(
            env,
            CallStaticObjectMethodA,
            java.class,
            java.cookies,
            [jvalue {
                l: java_string(env, &http)
            }]
            .as_ptr()
        );
        let cookies = clear(env)
            .then(|| rust_string(env, cookies))
            .filter(|c| !c.is_empty());
        let (bytes, accept) = opening(&target, request, protocols, cookies);
        let socket = Arc::new(Socket {
            key,
            channel: Arc::downgrade(&channel),
            hold: Hold::default(),
            state: Mutex::new(State {
                phase: Phase::Opening { accept },
                incoming: Vec::new(),
                message: Vec::new(),
                kind: BINARY,
                connection: ptr::null_mut(),
                pending: VecDeque::new(),
                close_sent: false,
            }),
        });
        sockets()
            .get_or_insert_with(HashMap::new)
            .insert(key, socket.clone());
        channel.link(socket.clone());
        let array = env_call!(env, NewByteArray, bytes.len() as jsize);
        let connection = if array.is_null() {
            ptr::null_mut()
        } else {
            env_call!(
                env,
                SetByteArrayRegion,
                array,
                0,
                bytes.len() as jsize,
                bytes.as_ptr().cast()
            );
            env_call!(
                env,
                CallStaticObjectMethodA,
                java.class,
                java.socket_open,
                [
                    jvalue { j: key },
                    jvalue {
                        l: java_string(env, &target.host)
                    },
                    jvalue {
                        i: target.port as jint
                    },
                    jvalue { z: target.secure },
                    jvalue { l: array },
                ]
                .as_ptr()
            )
        };
        let started = clear(env) && !connection.is_null();
        if started {
            socket.state().connection = env_call!(env, NewGlobalRef, connection);
            // Given up while it started.
            if channel.is_done() {
                socket.abort();
            }
        }
        env_call!(env, PopLocalFrame, ptr::null_mut());
        started
    };
    if !started {
        sockets().as_mut().and_then(|s| s.remove(&key));
        channel.fail(Error::Platform("the socket could not start".into()));
    }
}
