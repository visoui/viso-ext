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
//! loop {
//!     match events.next().await {
//!         // Answered on the system's screen: connect, then say so.
//!         CallEvent::Answered(id) => {
//!             let _ = calls.connected(&id);
//!         }
//!         // The call's sound may start, or is over.
//!         CallEvent::AudioStarted | CallEvent::AudioStopped => {}
//!         CallEvent::Declined(_) | CallEvent::Missed(_) | CallEvent::Ended(_) => break,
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
//! | iOS | CallKit: the system's call screen, on the lock screen too, and Recents | PushKit VoIP pushes |
//! | Android | Telecom (self-managed calls), a full-screen call notification with Answer and Decline | FCM data messages, through `viso-push` |
//! | macOS, Linux | an urgent notification with Answer and Decline, through `viso-local-notification` | the app's |
//! | Windows, web | an urgent notification; the app rings the call on its own screen | the app's |
//!
//! - **iOS**: CallKit activates the audio session as a call's sound may
//!   start; `viso-audio`'s streams wait for [`CallEvent::AudioStarted`].
//!   A call back from Recents or a contact comes as [`CallEvent::Dial`].
//!   A VoIP push must be reported as it comes, which the crate does before
//!   the app is up: iOS stops waking an app whose pushes ring no call.
//! - **Android**: a foreground service keeps the app, its microphone and
//!   camera going while a call is under way; answering opens the app over
//!   the lock screen. A pushed call rings a minute at most while the app is
//!   not up to end it, then is [`CallEvent::Missed`].
//! - **macOS, Windows, Linux, web**: the app shows the call itself; the
//!   notification only rings it, and is withdrawn once the call stops
//!   ringing. The app asks the user's leave to notify with
//!   `viso-local-notification`'s `request_permission`.
//! - A process with no system call integration (a test's, a bare
//!   executable, an app on the iOS simulator, whose CallKit ends every
//!   call at once) gets what it asks done at once and told back, and the
//!   app shows its calls itself.
//!
//! The crate declares what it needs itself: the VoIP and audio background
//! modes and the push entitlement on iOS, the Telecom permissions and
//! services on Android. The app names `microphone` (and `camera`, for video
//! calls) under `[package.permissions]` in `Viso.toml`, with the reason the
//! user reads.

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
