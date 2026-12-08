//! Apple's systems: EventKit. The one event store lives on a thread of the
//! crate's own, which does each call's work in turn, so the caller never
//! waits on a query; the requests for leave and the reminders' fetches
//! answer from EventKit's completion handlers.

use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, SystemTime};

use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{Bool, NSObjectProtocol};
use objc2::{AnyThread, sel};
use objc2_core_graphics::CGColor;
use objc2_event_kit::{
    EKAlarm, EKAuthorizationStatus, EKCalendar, EKCalendarItem, EKEntityType, EKEvent,
    EKEventStore, EKRecurrenceDayOfWeek, EKRecurrenceEnd, EKRecurrenceFrequency, EKRecurrenceRule,
    EKReminder, EKSpan, EKWeekday,
};
use objc2_foundation::{
    NSArray, NSCalendar, NSCalendarUnit, NSDate, NSDateComponentUndefined, NSDateComponents,
    NSError, NSString, NSTimeZone,
};
use viso_common::{OnceCompleter, PermissionState, Reply, ServiceError, ServiceResult, reply};

use crate::day::{Day, Weekday, at_millis, millis};
use crate::{
    Alarm, Calendar, Due, Ends, Event, Filter, Frequency, Kind, Recurrence, Reminder, Span, When,
};

/// A call's work, done on the store's thread.
type Job = Box<dyn FnOnce(&EKEventStore) + Send>;

/// The store's thread, reached by the jobs it is sent.
#[derive(Clone)]
pub(crate) struct System {
    jobs: Sender<Job>,
}

static SHARED: OnceLock<System> = OnceLock::new();

impl System {
    pub(crate) fn shared() -> Self {
        SHARED
            .get_or_init(|| {
                let (jobs, waiting) = mpsc::channel::<Job>();
                let _ = std::thread::Builder::new()
                    .name("viso-calendar".into())
                    .spawn(move || {
                        // SAFETY: an event store made and used on this
                        // thread alone.
                        let store = unsafe { EKEventStore::new() };
                        let mut seen = [granted(Kind::Events), granted(Kind::Reminders)];
                        for job in waiting {
                            // A store opened before the user granted leave
                            // sees no calendars until it is reset.
                            let now = [granted(Kind::Events), granted(Kind::Reminders)];
                            if now.iter().zip(seen).any(|(&now, was)| now && !was) {
                                // SAFETY: the store is this thread's.
                                unsafe { store.reset() };
                            }
                            seen = now;
                            autoreleasepool(|_| job(&store));
                        }
                    });
                System { jobs }
            })
            .clone()
    }

    /// `work` done on the store's thread, its answer the reply's.
    fn run<T: Send + 'static>(
        &self,
        work: impl FnOnce(&EKEventStore) -> ServiceResult<T> + Send + 'static,
    ) -> Reply<T> {
        let (done, reply) = reply();
        // A store's thread that is gone drops the job, which cancels it.
        let _ = self
            .jobs
            .send(Box::new(move |store| done.complete(work(store))));
        reply
    }

    pub(crate) fn permission(&self, kind: Kind) -> PermissionState {
        permission(kind)
    }

    /// EventKit's first answer of where the leave stands takes a moment,
    /// so the request reads it on the store's thread.
    pub(crate) fn request_permission(&self, kind: Kind) -> Reply<PermissionState> {
        let (done, reply) = reply();
        let done = Arc::new(OnceCompleter::new(done));
        let _ = self.jobs.send(Box::new(move |store| {
            let state = permission(kind);
            if state != PermissionState::Prompt {
                done.complete(Ok(state));
                return;
            }
            let block = RcBlock::new(move |granted: Bool, _error: *mut NSError| {
                done.complete(Ok(if granted.as_bool() {
                    PermissionState::Granted
                } else {
                    PermissionState::Denied
                }));
            });
            let full = match kind {
                Kind::Events => sel!(requestFullAccessToEventsWithCompletion:),
                Kind::Reminders => sel!(requestFullAccessToRemindersWithCompletion:),
            };
            // SAFETY: the store is this thread's; the block is retained by
            // EventKit until it is called. The full-access requests are
            // iOS 17's and macOS 14's, the older one before them.
            unsafe {
                if store.respondsToSelector(full) {
                    match kind {
                        Kind::Events => {
                            store.requestFullAccessToEventsWithCompletion(RcBlock::as_ptr(&block))
                        }
                        Kind::Reminders => store
                            .requestFullAccessToRemindersWithCompletion(RcBlock::as_ptr(&block)),
                    }
                } else {
                    #[allow(deprecated)]
                    store.requestAccessToEntityType_completion(
                        entity(kind),
                        RcBlock::as_ptr(&block),
                    );
                }
            }
        }));
        reply
    }

    pub(crate) fn calendars(&self, kind: Kind) -> Reply<Vec<Calendar>> {
        self.run(move |store| {
            allowed(kind)?;
            // SAFETY: the store is this thread's.
            unsafe {
                let default = match kind {
                    Kind::Events => store.defaultCalendarForNewEvents(),
                    Kind::Reminders => store.defaultCalendarForNewReminders(),
                }
                .map(|c| c.calendarIdentifier().to_string());
                Ok(store
                    .calendarsForEntityType(entity(kind))
                    .iter()
                    .map(|c| calendar(&c, kind, default.as_deref()))
                    .collect())
            }
        })
    }

    pub(crate) fn events(
        &self,
        from: SystemTime,
        to: SystemTime,
        calendars: Vec<String>,
    ) -> Reply<Vec<Event>> {
        self.run(move |store| {
            allowed(Kind::Events)?;
            let Some(calendars) = named(store, &calendars) else {
                return Ok(Vec::new());
            };
            // SAFETY: the store is this thread's.
            let found = unsafe {
                let predicate = store.predicateForEventsWithStartDate_endDate_calendars(
                    &date(from),
                    &date(to),
                    calendars.as_deref(),
                );
                store.eventsMatchingPredicate(&predicate)
            };
            let mut events: Vec<Event> = found.iter().filter_map(|e| event(&e)).collect();
            events.sort_by_key(Event::start);
            Ok(events)
        })
    }

    pub(crate) fn save_event(&self, event: Event, span: Span) -> Reply<Event> {
        self.run(move |store| {
            allowed(Kind::Events)?;
            let new = event.id.is_empty();
            let found = if new {
                // SAFETY: the store is this thread's.
                unsafe { EKEvent::eventWithEventStore(store) }
            } else {
                find(store, &event)?
            };
            let before = self::event(&found);
            // SAFETY: the event is the store's, on its thread.
            unsafe {
                if !event.calendar.is_empty() || new {
                    found.setCalendar(Some(&*target(store, &event.calendar, Kind::Events)?));
                }
                found.setTitle(Some(&NSString::from_str(&event.title)));
                found.setLocation(text(&event.location).as_deref());
                found.setNotes(text(&event.notes).as_deref());
                match &event.when {
                    When::At {
                        start,
                        end,
                        time_zone,
                    } => {
                        found.setAllDay(false);
                        found.setStartDate(Some(&date(*start)));
                        found.setEndDate(Some(&date(*end)));
                        let zone = time_zone
                            .as_deref()
                            .and_then(|name| {
                                NSTimeZone::timeZoneWithName(&NSString::from_str(name))
                            })
                            .unwrap_or_else(NSTimeZone::localTimeZone);
                        found.setTimeZone(Some(&zone));
                    }
                    When::Days { first, last } => {
                        found.setAllDay(true);
                        found.setStartDate(Some(&*day_date(*first)?));
                        found.setEndDate(Some(&*day_date(*last)?));
                    }
                }
                if before.as_ref().map(|e| &e.alarms) != Some(&event.alarms) {
                    set_alarms(&found, &event.alarms);
                }
                // An occurrence changed alone keeps no rule of its own.
                let repeats = before.as_ref().and_then(|e| e.recurrence.as_ref());
                let same = match (repeats, &event.recurrence) {
                    (Some(old), Some(new)) => old.same_as(new),
                    (None, None) => true,
                    _ => false,
                };
                if !same && (span == Span::Future || repeats.is_none()) {
                    set_recurrence(&found, event.recurrence.as_ref());
                }
                let span = match span {
                    Span::Future => EKSpan::FutureEvents,
                    Span::This => EKSpan::ThisEvent,
                };
                store
                    .saveEvent_span_commit_error(&found, span, true)
                    .map_err(failed)?;
            }
            self::event(&found)
                .ok_or_else(|| ServiceError::Failed("the event was not saved".into()))
        })
    }

    pub(crate) fn remove_event(&self, event: Event, span: Span) -> Reply<()> {
        self.run(move |store| {
            allowed(Kind::Events)?;
            let found = find(store, &event)?;
            let span = match span {
                Span::Future => EKSpan::FutureEvents,
                Span::This => EKSpan::ThisEvent,
            };
            // SAFETY: the event is the store's, on its thread.
            unsafe { store.removeEvent_span_commit_error(&found, span, true) }.map_err(failed)
        })
    }

    pub(crate) fn reminders(&self, filter: Filter, calendars: Vec<String>) -> Reply<Vec<Reminder>> {
        let (done, reply) = reply();
        let done = Arc::new(OnceCompleter::new(done));
        let _ = self.jobs.send(Box::new(move |store| {
            if let Err(error) = allowed(Kind::Reminders) {
                done.complete(Err(error));
                return;
            }
            let Some(calendars) = named(store, &calendars) else {
                done.complete(Ok(Vec::new()));
                return;
            };
            let answer = Arc::clone(&done);
            let block = RcBlock::new(move |found: *mut NSArray<EKReminder>| {
                // SAFETY: EventKit hands a live array, or null, for the
                // handler's call.
                let found = unsafe { found.as_ref() };
                answer.complete(Ok(found.map_or_else(Vec::new, |found| {
                    found.iter().map(|r| reminder(&r)).collect()
                })));
            });
            // SAFETY: the store is this thread's; EventKit keeps the block
            // until it calls it.
            unsafe {
                let calendars = calendars.as_deref();
                let predicate = match filter {
                    Filter::Incomplete => store
                        .predicateForIncompleteRemindersWithDueDateStarting_ending_calendars(
                            None, None, calendars,
                        ),
                    Filter::Completed => store
                        .predicateForCompletedRemindersWithCompletionDateStarting_ending_calendars(
                            None, None, calendars,
                        ),
                    Filter::All => store.predicateForRemindersInCalendars(calendars),
                };
                store.fetchRemindersMatchingPredicate_completion(&predicate, &block);
            }
        }));
        reply
    }

    pub(crate) fn save_reminder(&self, reminder: Reminder) -> Reply<Reminder> {
        self.run(move |store| {
            allowed(Kind::Reminders)?;
            let new = reminder.id.is_empty();
            let found = if new {
                // SAFETY: the store is this thread's.
                unsafe { EKReminder::reminderWithEventStore(store) }
            } else {
                find_reminder(store, &reminder.id)?
            };
            let before = self::reminder(&found);
            // SAFETY: the reminder is the store's, on its thread.
            unsafe {
                if !reminder.calendar.is_empty() || new {
                    found.setCalendar(Some(&*target(store, &reminder.calendar, Kind::Reminders)?));
                }
                found.setTitle(Some(&NSString::from_str(&reminder.title)));
                found.setNotes(text(&reminder.notes).as_deref());
                if before.due != reminder.due || new {
                    found.setDueDateComponents(reminder.due.map(due_components).as_deref());
                }
                found.setPriority(usize::from(reminder.priority));
                match reminder.completed {
                    Some(at) => found.setCompletionDate(Some(&date(at))),
                    None => found.setCompleted(false),
                }
                if before.alarms != reminder.alarms {
                    set_alarms(&found, &reminder.alarms);
                }
                store
                    .saveReminder_commit_error(&found, true)
                    .map_err(failed)?;
            }
            Ok(self::reminder(&found))
        })
    }

    pub(crate) fn remove_reminder(&self, reminder: Reminder) -> Reply<()> {
        self.run(move |store| {
            allowed(Kind::Reminders)?;
            let found = find_reminder(store, &reminder.id)?;
            // SAFETY: the reminder is the store's, on its thread.
            unsafe { store.removeReminder_commit_error(&found, true) }.map_err(failed)
        })
    }
}

fn entity(kind: Kind) -> EKEntityType {
    match kind {
        Kind::Events => EKEntityType::Event,
        Kind::Reminders => EKEntityType::Reminder,
    }
}

/// Where the leave for `kind` stands. EventKit's first answer in a process
/// takes a moment; later ones are quick.
fn permission(kind: Kind) -> PermissionState {
    // SAFETY: a class method, safe on any thread.
    match unsafe { EKEventStore::authorizationStatusForEntityType(entity(kind)) } {
        EKAuthorizationStatus::FullAccess => PermissionState::Granted,
        // Write-only leave asks again for the full one.
        EKAuthorizationStatus::NotDetermined | EKAuthorizationStatus::WriteOnly => {
            PermissionState::Prompt
        }
        _ => PermissionState::Denied,
    }
}

fn granted(kind: Kind) -> bool {
    // SAFETY: a class method, safe on any thread.
    let status = unsafe { EKEventStore::authorizationStatusForEntityType(entity(kind)) };
    status == EKAuthorizationStatus::FullAccess
}

/// `Denied` unless the user let the app read and write `kind`.
fn allowed(kind: Kind) -> ServiceResult<()> {
    if granted(kind) {
        Ok(())
    } else {
        Err(ServiceError::Denied)
    }
}

fn failed(error: Retained<NSError>) -> ServiceError {
    ServiceError::Failed(error.localizedDescription().to_string())
}

fn missing(what: &str) -> ServiceError {
    ServiceError::Failed(format!("no such {what}"))
}

/// `text` for EventKit: none when empty.
fn text(text: &str) -> Option<Retained<NSString>> {
    (!text.is_empty()).then(|| NSString::from_str(text))
}

fn date(time: SystemTime) -> Retained<NSDate> {
    NSDate::dateWithTimeIntervalSince1970(millis(time) as f64 / 1000.0)
}

fn time(date: &NSDate) -> SystemTime {
    at_millis((date.timeIntervalSince1970() * 1000.0).round() as i64)
}

/// The day `date` falls on in the device's zone.
fn day_of(date: &NSDate) -> Option<Day> {
    let calendar = NSCalendar::currentCalendar();
    let units = NSCalendarUnit::Year | NSCalendarUnit::Month | NSCalendarUnit::Day;
    let parts = calendar.components_fromDate(units, date);
    day_of_parts(&parts)
}

fn day_of_parts(parts: &NSDateComponents) -> Option<Day> {
    Day::new(
        i32::try_from(parts.year()).ok()?,
        u32::try_from(parts.month()).ok()?,
        u32::try_from(parts.day()).ok()?,
    )
}

/// `day`'s midnight in the device's zone.
fn day_date(day: Day) -> ServiceResult<Retained<NSDate>> {
    NSCalendar::currentCalendar()
        .dateFromComponents(&day_parts(day))
        .ok_or_else(|| ServiceError::Failed(format!("no date for {day}")))
}

fn day_parts(day: Day) -> Retained<NSDateComponents> {
    let parts = NSDateComponents::new();
    parts.setYear(day.year() as isize);
    parts.setMonth(day.month() as isize);
    parts.setDay(day.day() as isize);
    parts
}

/// `due` as a reminder's due date: the day alone, or the day and the hour
/// in the device's zone.
fn due_components(due: Due) -> Retained<NSDateComponents> {
    match due {
        Due::Day(day) => day_parts(day),
        Due::At(at) => {
            let calendar = NSCalendar::currentCalendar();
            let units = NSCalendarUnit::Year
                | NSCalendarUnit::Month
                | NSCalendarUnit::Day
                | NSCalendarUnit::Hour
                | NSCalendarUnit::Minute
                | NSCalendarUnit::Second
                | NSCalendarUnit::TimeZone;
            calendar.components_fromDate(units, &date(at))
        }
    }
}

/// The calendars `ids` name: `Some(None)` for every one when none is
/// named, `None` when none of those named is there.
fn named(store: &EKEventStore, ids: &[String]) -> Option<Option<Retained<NSArray<EKCalendar>>>> {
    if ids.is_empty() {
        return Some(None);
    }
    let found: Vec<Retained<EKCalendar>> = ids
        .iter()
        // SAFETY: the store is this thread's.
        .filter_map(|id| unsafe { store.calendarWithIdentifier(&NSString::from_str(id)) })
        .collect();
    (!found.is_empty()).then(|| Some(NSArray::from_retained_slice(&found)))
}

/// The writable calendar of `kind` `id` names, or the default one for none.
fn target(store: &EKEventStore, id: &str, kind: Kind) -> ServiceResult<Retained<EKCalendar>> {
    // SAFETY: the store is this thread's.
    let calendar = unsafe {
        if id.is_empty() {
            match kind {
                Kind::Events => store.defaultCalendarForNewEvents(),
                Kind::Reminders => store.defaultCalendarForNewReminders(),
            }
        } else {
            store.calendarWithIdentifier(&NSString::from_str(id))
        }
    }
    .ok_or_else(|| missing("calendar"))?;
    // SAFETY: as above.
    if unsafe { !calendar.allowsContentModifications() } {
        return Err(ServiceError::Failed(format!(
            "{} is read-only",
            // SAFETY: as above.
            unsafe { calendar.title() }
        )));
    }
    Ok(calendar)
}

fn calendar(calendar: &EKCalendar, kind: Kind, default: Option<&str>) -> Calendar {
    // SAFETY: a calendar of the store's, read on its thread.
    unsafe {
        let id = calendar.calendarIdentifier().to_string();
        Calendar {
            default: default == Some(id.as_str()),
            id,
            title: calendar.title().to_string(),
            color: calendar.CGColor().map_or(0, |c| rgb(&c)),
            account: calendar
                .source()
                .map(|s| s.title().to_string())
                .unwrap_or_default(),
            writable: calendar.allowsContentModifications(),
            kind,
        }
    }
}

/// `color` as `0xRRGGBB`, from its components: red, green and blue, or a
/// grey.
fn rgb(color: &CGColor) -> u32 {
    let count = CGColor::number_of_components(Some(color));
    let components = CGColor::components(Some(color));
    if components.is_null() || count == 0 {
        return 0;
    }
    // SAFETY: CoreGraphics hands `count` components, alive with the color.
    let components = unsafe { std::slice::from_raw_parts(components, count) };
    let channel = |c: f64| (c.clamp(0.0, 1.0) * 255.0).round() as u32;
    let (r, g, b) = if count >= 3 {
        (components[0], components[1], components[2])
    } else {
        (components[0], components[0], components[0])
    };
    channel(r) << 16 | channel(g) << 8 | channel(b)
}

/// The event `event` names: its occurrence, for a repeating one.
fn find(store: &EKEventStore, event: &Event) -> ServiceResult<Retained<EKEvent>> {
    let id = NSString::from_str(&event.id);
    if let Some(occurrence) = event.occurrence {
        // Moved alone, the occurrence may start elsewhere than the series
        // puts it: both places are searched.
        let day = Duration::from_secs(86_400);
        let from = occurrence.min(event.start()) - day;
        let to = occurrence.max(event.end()) + day;
        // SAFETY: the store is this thread's.
        let found = unsafe {
            let predicate = store.predicateForEventsWithStartDate_endDate_calendars(
                &date(from),
                &date(to),
                None,
            );
            store.eventsMatchingPredicate(&predicate)
        };
        let wanted = millis(occurrence);
        // SAFETY: as above.
        let same = found.iter().find(|e| unsafe {
            e.eventIdentifier().is_some_and(|i| i.isEqualToString(&id))
                && e.occurrenceDate()
                    .is_some_and(|d| millis(time(&d)) == wanted)
        });
        if let Some(same) = same {
            return Ok(same);
        }
    }
    // SAFETY: as above.
    unsafe { store.eventWithIdentifier(&id) }.ok_or_else(|| missing("event"))
}

fn find_reminder(store: &EKEventStore, id: &str) -> ServiceResult<Retained<EKReminder>> {
    // SAFETY: the store is this thread's.
    unsafe { store.calendarItemWithIdentifier(&NSString::from_str(id)) }
        .and_then(|item| item.downcast::<EKReminder>().ok())
        .ok_or_else(|| missing("reminder"))
}

/// `event` as the crate has it; `None` for one never saved.
fn event(event: &EKEvent) -> Option<Event> {
    // SAFETY: an event of the store's, read on its thread.
    unsafe {
        let id = event.eventIdentifier()?.to_string();
        let start = event.startDate();
        let when = if event.isAllDay() {
            let first = day_of(&start)?;
            // An all-day event ends in its last day, or at the midnight
            // after it.
            let last = day_of(&NSDate::dateWithTimeIntervalSince1970(
                event.endDate().timeIntervalSince1970() - 1.0,
            ))
            .unwrap_or(first)
            .max(first);
            When::Days { first, last }
        } else {
            When::At {
                start: time(&start),
                end: time(&event.endDate()),
                time_zone: event.timeZone().map(|z| z.name().to_string()),
            }
        };
        let recurrence = recurrence(event);
        let occurrence = if recurrence.is_some() || event.isDetached() {
            event.occurrenceDate().map(|d| time(&d))
        } else {
            None
        };
        Some(Event {
            id,
            calendar: event
                .calendar()
                .map(|c| c.calendarIdentifier().to_string())
                .unwrap_or_default(),
            title: event.title().to_string(),
            location: event.location().map(|l| l.to_string()).unwrap_or_default(),
            notes: event.notes().map(|n| n.to_string()).unwrap_or_default(),
            when,
            alarms: alarms(event),
            recurrence,
            occurrence,
        })
    }
}

fn reminder(reminder: &EKReminder) -> Reminder {
    // SAFETY: a reminder of the store's, read on its thread or in the
    // fetch's handler.
    unsafe {
        let due = reminder.dueDateComponents().and_then(|parts| {
            if parts.hour() == NSDateComponentUndefined {
                day_of_parts(&parts).map(Due::Day)
            } else {
                NSCalendar::currentCalendar()
                    .dateFromComponents(&parts)
                    .map(|d| Due::At(time(&d)))
            }
        });
        Reminder {
            id: reminder.calendarItemIdentifier().to_string(),
            calendar: reminder
                .calendar()
                .map(|c| c.calendarIdentifier().to_string())
                .unwrap_or_default(),
            title: reminder.title().to_string(),
            notes: reminder.notes().map(|n| n.to_string()).unwrap_or_default(),
            due,
            priority: u8::try_from(reminder.priority()).unwrap_or(0).min(9),
            completed: if reminder.isCompleted() {
                Some(
                    reminder
                        .completionDate()
                        .map_or(SystemTime::UNIX_EPOCH, |d| time(&d)),
                )
            } else {
                None
            },
            alarms: alarms(reminder),
        }
    }
}

fn alarms(item: &EKCalendarItem) -> Vec<Alarm> {
    // SAFETY: an item of the store's, read on its thread.
    unsafe {
        item.alarms().map_or_else(Vec::new, |alarms| {
            alarms
                .iter()
                .map(|alarm| match alarm.absoluteDate() {
                    Some(at) => Alarm::At(time(&at)),
                    // Negative before the start; one after it alerts at
                    // the start.
                    None => {
                        Alarm::Before(Duration::from_secs_f64((-alarm.relativeOffset()).max(0.0)))
                    }
                })
                .collect()
        })
    }
}

/// # Safety
///
/// `item` is the store's, on its thread.
unsafe fn set_alarms(item: &EKCalendarItem, alarms: &[Alarm]) {
    let alarms: Vec<Retained<EKAlarm>> = alarms
        .iter()
        // SAFETY: making alarms touches no store.
        .map(|alarm| unsafe {
            match alarm {
                Alarm::Before(before) => EKAlarm::alarmWithRelativeOffset(-before.as_secs_f64()),
                Alarm::At(at) => EKAlarm::alarmWithAbsoluteDate(&date(*at)),
            }
        })
        .collect();
    // SAFETY: the caller's contract.
    unsafe { item.setAlarms(Some(&NSArray::from_retained_slice(&alarms))) };
}

/// How `item` repeats, as far as [`Recurrence`] says: its first rule.
fn recurrence(item: &EKCalendarItem) -> Option<Recurrence> {
    // SAFETY: an item of the store's, read on its thread.
    unsafe {
        let rule = item.recurrenceRules()?.firstObject()?;
        let frequency = match rule.frequency() {
            EKRecurrenceFrequency::Daily => Frequency::Daily,
            EKRecurrenceFrequency::Weekly => Frequency::Weekly,
            EKRecurrenceFrequency::Monthly => Frequency::Monthly,
            EKRecurrenceFrequency::Yearly => Frequency::Yearly,
            _ => return None,
        };
        let weekdays = rule.daysOfTheWeek().map_or_else(Vec::new, |days| {
            days.iter()
                .filter(|d| d.weekNumber() == 0)
                .filter_map(|d| weekday(d.dayOfTheWeek()))
                .collect()
        });
        let ends = match rule.recurrenceEnd() {
            Some(end) => match end.endDate() {
                Some(date) => Ends::On(time(&date)),
                None => Ends::After(u32::try_from(end.occurrenceCount()).unwrap_or(u32::MAX)),
            },
            None => Ends::Never,
        };
        Some(
            Recurrence::new(frequency)
                .every(u32::try_from(rule.interval()).unwrap_or(1))
                .on(&weekdays)
                .ends(ends),
        )
    }
}

/// # Safety
///
/// `item` is the store's, on its thread.
unsafe fn set_recurrence(item: &EKCalendarItem, recurrence: Option<&Recurrence>) {
    let Some(recurrence) = recurrence else {
        // SAFETY: the caller's contract.
        unsafe { item.setRecurrenceRules(None) };
        return;
    };
    let frequency = match recurrence.frequency {
        Frequency::Daily => EKRecurrenceFrequency::Daily,
        Frequency::Weekly => EKRecurrenceFrequency::Weekly,
        Frequency::Monthly => EKRecurrenceFrequency::Monthly,
        Frequency::Yearly => EKRecurrenceFrequency::Yearly,
    };
    // SAFETY: making a rule touches no store; setting it is the caller's
    // contract.
    unsafe {
        let end = match recurrence.ends {
            Ends::Never => None,
            Ends::After(count) => Some(EKRecurrenceEnd::recurrenceEndWithOccurrenceCount(
                count as usize,
            )),
            Ends::On(at) => Some(EKRecurrenceEnd::recurrenceEndWithEndDate(&date(at))),
        };
        let days: Vec<Retained<EKRecurrenceDayOfWeek>> = recurrence
            .weekdays
            .iter()
            .map(|d| EKRecurrenceDayOfWeek::dayOfWeek(ek_weekday(*d)))
            .collect();
        let days = (!days.is_empty()).then(|| NSArray::from_retained_slice(&days));
        let rule = EKRecurrenceRule::initRecurrenceWithFrequency_interval_daysOfTheWeek_daysOfTheMonth_monthsOfTheYear_weeksOfTheYear_daysOfTheYear_setPositions_end(
            EKRecurrenceRule::alloc(),
            frequency,
            recurrence.interval.max(1) as isize,
            days.as_deref(),
            None,
            None,
            None,
            None,
            None,
            end.as_deref(),
        );
        item.setRecurrenceRules(Some(&NSArray::from_retained_slice(&[rule])));
    }
}

fn weekday(day: EKWeekday) -> Option<Weekday> {
    // EventKit counts from Sunday, 1.
    let from_monday = (day.0 + 5).rem_euclid(7);
    Weekday::ALL
        .get(usize::try_from(from_monday).ok()?)
        .copied()
}

fn ek_weekday(day: Weekday) -> EKWeekday {
    EKWeekday((day.index() as isize + 1) % 7 + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weekdays_go_both_ways() {
        assert_eq!(weekday(EKWeekday::Sunday), Some(Weekday::Sunday));
        assert_eq!(weekday(EKWeekday::Monday), Some(Weekday::Monday));
        for day in Weekday::ALL {
            assert_eq!(weekday(ek_weekday(day)), Some(day));
        }
    }

    #[test]
    fn without_leave_the_calendars_are_denied() {
        // A test binary is never granted the calendars.
        let system = System::shared();
        if system.permission(Kind::Events) == PermissionState::Granted {
            return;
        }
        let mut reply = system.calendars(Kind::Events);
        let answer = loop {
            if let Some(answer) = reply.try_take() {
                break answer;
            }
            std::thread::sleep(Duration::from_millis(5));
        };
        assert!(matches!(answer, Err(ServiceError::Denied)), "{answer:?}");
    }
}
