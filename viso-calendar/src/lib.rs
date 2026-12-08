//! Calendars and reminders: read the user's events and reminders, add
//! them, change them and remove them, once the user lets the app.
//!
//! ```no_run
//! use std::time::{Duration, SystemTime};
//! use viso_calendar::{Alarm, Event, Kind, Span, Store, When};
//!
//! # async fn plan() -> viso_calendar::ServiceResult<()> {
//! let store = Store::new();
//! if !store.request_permission(Kind::Events).await?.is_granted() {
//!     return Ok(());
//! }
//! let now = SystemTime::now();
//! let week = store.events(now, now + Duration::from_secs(7 * 86_400), &[] as &[&str]).await?;
//! println!("{} events this week", week.len());
//!
//! let start = now + Duration::from_secs(3600);
//! let mut event = Event::new("Dentist", When::at(start, start + Duration::from_secs(1800)));
//! event.alarms.push(Alarm::minutes_before(30));
//! let saved = store.save_event(&event, Span::This).await?;
//! # let _ = saved;
//! # Ok(())
//! # }
//! ```
//!
//! An event's [`When`] is a span of instants, kept in a time zone, or whole
//! [`Day`]s. A repeating event is read as its occurrences, each with the
//! series' `id` and its [`occurrence`](Event::occurrence); a change or a
//! removal takes the occurrence alone or those after it too ([`Span`]).
//!
//! With the `dsl` feature, [`dsl`] is the `viso::calendar` library `.vs`
//! views import.
//!
//! # Platforms
//!
//! | Platform | Events | Reminders |
//! |---|---|---|
//! | macOS, iOS | EventKit | EventKit |
//! | Android | the calendar provider (`CalendarContract`) | none |
//! | Windows, Linux, the web | none | none |
//!
//! The app gives its reasons in `Viso.toml`:
//!
//! ```toml
//! [package.permissions]
//! calendars = "Adds your bookings to your calendar"
//! reminders = "Keeps your to-dos in Reminders"
//! ```
//!
//! Where there are no calendars, the leave answers denied and every call
//! fails with [`ServiceError::Unsupported`]; [`Store::mock`] keeps them in
//! memory, for tests.

mod day;
#[cfg(feature = "dsl")]
pub mod dsl;
mod event;
mod mock;
mod os;
mod recurrence;
mod reminder;
mod store;
#[cfg(any(target_os = "android", test))]
mod wire;

pub use day::{Day, Weekday};
#[cfg(feature = "dsl")]
pub use dsl::NATIVES;
pub use event::{Alarm, Calendar, Event, Kind, Span, When};
pub use mock::Mock;
pub use recurrence::{Ends, Frequency, Recurrence};
pub use reminder::{Due, Filter, Reminder};
pub use store::Store;
pub use viso_common::{PermissionState, Reply, ServiceError, ServiceResult};
