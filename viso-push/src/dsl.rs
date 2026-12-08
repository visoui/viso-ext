//! `viso::push` for `.vs` views (the `dsl` feature): register for pushes
//! and read the messages, with no Rust of the app's own.
//!
//! ```vs
//! import viso::push::{PushMessage, register, next_message, field}
//!
//! export component Inbox {
//!     state token = ""
//!     state last: Option<PushMessage> = None
//!
//!     task signup() -> Result<String, String> {
//!         // The server's VAPID key on the web; on Android, the Firebase
//!         // project: `Some(firebase("notes-1234", "1:…:android:…", "AIza…", "1234…"))`.
//!         await register(Some("BN4G…"), None)
//!     }
//!
//!     // The message after the one numbered `seen`, once it comes.
//!     task follow(seen: I64) -> PushMessage {
//!         await next_message(seen)
//!     }
//!
//!     action watch(seen: I64) {
//!         start follow(seen) as following {
//!             success (m) {
//!                 last = Some(m)
//!                 watch(m.number)
//!             }
//!         }
//!     }
//!
//!     effect begin {
//!         transaction {
//!             watch(0)
//!             start signup() as signing {
//!                 // Send `t` to the server, which pushes to it.
//!                 success (t) { token = t }
//!                 error (why) { token = "" }
//!             }
//!         }
//!     }
//!
//!     view {
//!         Text(last?.title ?? "No messages")
//!     }
//! }
//! ```
//!
//! The library holds one [`Push`] for the process, made on first use, and
//! one stream of its messages, numbered from 1 as they come; the newest
//! 64 are kept, so each view reads every message from where it last saw.
//! [`use_push`] puts another in its place, a [`Push::mock`] in a test.
//! A message's `link` also opens the app with it, which `on open_url`
//! hears (see [`Message::link`]).

use std::cell::RefCell;
use std::collections::VecDeque;
use std::future::{Future, poll_fn};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Wake, Waker};

use viso::native::{NativeData, NativeLibrary, native};

use crate::{Config, Firebase, Message, Messages, Push};

/// The library `.vs` imports as `viso::push`.
pub static NATIVES: &[&NativeLibrary] = &[&PUSH];

static PUSH: NativeLibrary = NativeLibrary {
    path: "viso::push",
    version: 1,
    functions: &[
        // The device's token, or why there is none: through the server's
        // VAPID key on the web, the Firebase project on Android.
        native!(task "register" async |_cx, vapid_key: Option<String>, firebase: Option<FirebaseProject>| -> Result<String, String> {
            let config = config(vapid_key, firebase);
            let reply = with(|inbox| inbox.push.register(&config));
            Ok(async move { Ok(reply.await.map_err(|e| e.to_string())) })
        }),
        // A Firebase project, from its `google-services.json`.
        native!(fn "firebase" |_cx, project_id: String, app_id: String, api_key: String, sender_id: String| -> FirebaseProject {
            Ok(FirebaseProject { project_id, app_id, api_key, sender_id })
        })
        .pure(),
        native!(task "unregister" async |_cx| -> Result<(), String> {
            let reply = with(|inbox| inbox.push.unregister());
            Ok(async move { Ok(reply.await.map_err(|e| e.to_string())) })
        }),
        // The first message numbered past `seen`, once there is one.
        native!(task "next_message" async |_cx, seen: i64| -> PushMessage {
            Ok(poll_fn(move |cx| with(|inbox| inbox.poll_after(seen, cx)).map(Ok)))
        }),
        // The value of the message's data for `key`.
        native!(fn "field" |_cx, message: PushMessage, key: String| -> Option<String> {
            Ok(message
                .data
                .into_iter()
                .find(|field| field.key == key)
                .map(|field| field.value))
        })
        .pure(),
    ],
    types: &[
        FirebaseProject::TYPE,
        PushMessage::TYPE,
        PushField::TYPE,
    ],
    traits: &[],
    derives: &[],
    widgets: &[],
    session: None,
};

/// The Firebase project an Android app receives through ([`Firebase`]),
/// made by `firebase(..)`.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::push::Firebase")]
pub struct FirebaseProject {
    pub project_id: String,
    pub app_id: String,
    pub api_key: String,
    pub sender_id: String,
}

/// A message pushed to the app ([`Message`]), numbered from 1 in the
/// order they came.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::push::PushMessage")]
pub struct PushMessage {
    pub number: i64,
    pub title: Option<String>,
    pub body: Option<String>,
    /// The link it opens the app with, when the user opens it.
    pub link: Option<String>,
    /// Whether the user opened the app from its notification.
    pub opened: bool,
    /// The payload's data, in the order received.
    pub data: Vec<PushField>,
}

/// One pair of a message's data.
#[derive(Debug, Clone, PartialEq, Default, NativeData)]
#[native(path = "viso::push::PushField")]
pub struct PushField {
    pub key: String,
    pub value: String,
}

/// The [`Config`] a view registers with.
fn config(vapid_key: Option<String>, firebase: Option<FirebaseProject>) -> Config {
    let mut config = Config::new();
    if let Some(key) = vapid_key {
        config = config.vapid_key(key);
    }
    if let Some(project) = firebase {
        config = config.firebase(Firebase {
            project_id: project.project_id,
            app_id: project.app_id,
            api_key: project.api_key,
            sender_id: project.sender_id,
        });
    }
    config
}

/// Have the library register and read through `push` from now on, its
/// messages numbered from 1 again: a [`Push::mock`] in a test.
pub fn use_push(push: Push) {
    INBOX.with(|inbox| *inbox.borrow_mut() = Some(Inbox::new(push)));
}

/// How many messages are kept for views to read.
const KEPT: usize = 64;

thread_local! {
    /// The library's push service and the messages it has had: views run
    /// on the UI thread.
    static INBOX: RefCell<Option<Inbox>> = const { RefCell::new(None) };
}

fn with<T>(f: impl FnOnce(&mut Inbox) -> T) -> T {
    INBOX.with(|inbox| {
        f(inbox
            .borrow_mut()
            .get_or_insert_with(|| Inbox::new(Push::new())))
    })
}

struct Inbox {
    push: Push,
    messages: Messages,
    /// The newest [`KEPT`] messages, oldest first.
    kept: VecDeque<PushMessage>,
    /// The number of the last message taken.
    count: i64,
    /// Wakes every view waiting when the stream has a message.
    waiting: Arc<Waiting>,
}

impl Inbox {
    fn new(push: Push) -> Inbox {
        Inbox {
            messages: push.messages(),
            push,
            kept: VecDeque::new(),
            count: 0,
            waiting: Arc::default(),
        }
    }

    /// The first message numbered past `seen`, taking what the stream
    /// has; else `cx` is woken when it has more.
    fn poll_after(&mut self, seen: i64, cx: &mut Context<'_>) -> Poll<PushMessage> {
        loop {
            if let Some(message) = self.kept.iter().find(|m| m.number > seen) {
                return Poll::Ready(message.clone());
            }
            self.waiting.add(cx.waker());
            let waker = Waker::from(self.waiting.clone());
            let polled = {
                let next = pin!(self.messages.next());
                next.poll(&mut Context::from_waker(&waker))
            };
            match polled {
                Poll::Ready(message) => self.take(message),
                Poll::Pending => return Poll::Pending,
            }
        }
    }

    fn take(&mut self, message: Message) {
        self.count += 1;
        if self.kept.len() == KEPT {
            self.kept.pop_front();
        }
        self.kept.push_back(PushMessage {
            number: self.count,
            title: message.title().map(str::to_owned),
            body: message.body().map(str::to_owned),
            link: message.link().map(str::to_owned),
            opened: message.is_opened(),
            data: message
                .data()
                .iter()
                .map(|(key, value)| PushField {
                    key: key.clone(),
                    value: value.clone(),
                })
                .collect(),
        });
    }
}

/// The wakers of the views waiting for a message.
#[derive(Default)]
struct Waiting(Mutex<Vec<Waker>>);

impl Waiting {
    fn add(&self, waker: &Waker) {
        let mut wakers = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !wakers.iter().any(|w| w.will_wake(waker)) {
            wakers.push(waker.clone());
        }
    }
}

impl Wake for Waiting {
    fn wake(self: Arc<Self>) {
        let wakers = std::mem::take(&mut *self.0.lock().unwrap_or_else(|e| e.into_inner()));
        for waker in wakers {
            waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Mock;

    #[test]
    fn schema() {
        viso::native::check(NATIVES, "natives.json");
    }

    #[test]
    fn each_waiting_view_reads_every_message_past_what_it_saw() {
        let mock = Mock::new();
        use_push(Push::mock(&mock));
        let woken = Arc::new(Waiting::default());
        let waker = Waker::from(woken.clone());
        let mut cx = Context::from_waker(&waker);
        assert!(with(|inbox| inbox.poll_after(0, &mut cx)).is_pending());
        mock.deliver(
            Message::new()
                .with("chat", "7")
                .with("link", "myapp://chat/7")
                .notification("Ann", "Lunch?")
                .opened(true),
        );
        mock.deliver(Message::new().with("chat", "8"));
        let first = match with(|inbox| inbox.poll_after(0, &mut cx)) {
            Poll::Ready(m) => m,
            Poll::Pending => panic!("the first message is there"),
        };
        assert_eq!(first.number, 1);
        assert_eq!(first.title.as_deref(), Some("Ann"));
        assert_eq!(first.link.as_deref(), Some("myapp://chat/7"));
        assert!(first.opened);
        assert_eq!(
            first.data,
            [
                PushField {
                    key: "chat".into(),
                    value: "7".into()
                },
                PushField {
                    key: "link".into(),
                    value: "myapp://chat/7".into()
                }
            ]
        );
        // Another view, past the first, has the second; a third waits.
        let second = with(|inbox| inbox.poll_after(1, &mut cx));
        assert!(matches!(second, Poll::Ready(ref m) if m.number == 2));
        assert!(with(|inbox| inbox.poll_after(2, &mut cx)).is_pending());
        assert_eq!(mock.opened_links(), ["myapp://chat/7"]);
    }

    #[test]
    fn a_config_from_a_view_is_the_crate_s() {
        assert_eq!(
            config(Some("key".into()), None),
            Config::new().vapid_key("key")
        );
        let project = FirebaseProject {
            project_id: "p".into(),
            app_id: "a".into(),
            api_key: "k".into(),
            sender_id: "s".into(),
        };
        let firebase = config(None, Some(project)).firebase_project().cloned();
        assert_eq!(firebase.map(|f| f.sender_id), Some("s".into()));
    }
}
