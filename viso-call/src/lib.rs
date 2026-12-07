//! The system's call integration: an app's calls ring and show as the
//! device's own, on the lock screen too, and what the user does to them
//! there comes back to the app.
//!
//! ```no_run
//! use viso_call::{CallEvent, CallId, Calls, Config, EndReason, Handle, IncomingCall};
//!
//! # async fn ring() {
//! let calls = Calls::new(Config::new("Chat"));
//! let mut events = calls.events();
//! // The app's signaling says a call comes in: the system rings it.
//! let id = CallId::new();
//! let call = IncomingCall::new(id.clone(), Handle::generic("ada")).name("Ada");
//! calls.report_incoming(call).await.unwrap();
//! while let Some(event) = Some(events.next().await) {
//!     match event {
//!         // Answered on the system's screen: connect, then say so.
//!         CallEvent::Answered(id) => {
//!             let _ = calls.connected(&id);
//!         }
//!         // The call's sound may start, or is over.
//!         CallEvent::AudioStarted | CallEvent::AudioStopped => {}
//!         CallEvent::Declined(_) | CallEvent::Ended(_) => break,
//!         _ => {}
//!     }
//! }
//! // The other side hung up.
//! calls.end(&id, EndReason::RemoteEnded);
//! # }
//! ```
//!
//! The app tells the system what it knows of its calls: one comes in
//! ([`Calls::report_incoming`]), one it places
//! ([`Calls::start_outgoing`]), one reaching the other side or connected
//! ([`Calls::connecting`], [`Calls::connected`]), one ended by the other
//! side ([`Calls::end`]). What the user does, on the system's screen or
//! through the app's own ([`Calls::answer`], [`Calls::hang_up`],
//! [`Calls::set_muted`], [`Calls::set_held`]), comes back as a
//! [`CallEvent`], once, in an order that makes sense: an answer to a call
//! no longer ringing is let go of, an end of one ringing is told as
//! declined. The app starts the call's sound on
//! [`CallEvent::AudioStarted`] and stops it on [`CallEvent::AudioStopped`].
//!
//! Replies are [`Reply`]s, one-shot futures that need no async runtime;
//! [`CallEvents`] is a stream read the same ways. [`Calls::mock`] carries
//! out the app's requests at once and plays the user, for tests.
//!
//! A call may come by a push while the app is not running: the system
//! rings it as the push comes, before the app is up, and
//! [`CallEvent::Pushed`] tells the app of it once it is. The push carries
//! the call under `viso_call`:
//!
//! ```json
//! {"viso_call": {"id": "6ba7b810-9dad-11d1-80b4-00c04fd430c8",
//!                "handle": "ada", "kind": "generic", "name": "Ada", "video": false},
//!  "room": "…"}
//! ```
//!
//! # Platforms
//!
//! | Platform | Rings with | Pushes |
//! |---|---|---|
//! | iOS | CallKit | PushKit VoIP pushes |
//! | Android | Telecom (a self-managed `ConnectionService`), a full-screen call notification | FCM data messages, through `viso-push` |
//! | macOS, Windows, Linux, web | the app's own screen | the app's |
//!
//! Where the system has no call integration, what the app asks is done at
//! once and told back, and the app shows the call itself.

mod call;
mod calls;
mod config;
mod ledger;
mod mock;
mod os;

pub use call::{
    CallEvent, CallId, CallInfo, CallState, EndReason, Handle, HandleKind, IncomingCall,
    OutgoingCall,
};
pub use calls::Calls;
pub use config::Config;
pub use ledger::{CallEvents, NextEvent};
pub use mock::{Mock, Request};
pub use os::{Action, Update};
pub use viso_common::{Reply, ServiceError, ServiceResult};
