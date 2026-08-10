//! macOS: Foundation's `NSBackgroundActivityScheduler`, which runs work
//! while the app runs, in the background too, at moments the system picks
//! for power and load. One activity per task id, kept until cancelled; it
//! does not launch a closed app. A task the system would rather defer
//! reports itself expired, and completing it then defers it.

use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_foundation::{
    NSBackgroundActivityCompletionHandler, NSBackgroundActivityResult,
    NSBackgroundActivityScheduler, NSString,
};
use viso_common::Reply;

use crate::{Request, Task, task};

/// An activity, shared with the threads its block and its task run on.
struct Activity(Retained<NSBackgroundActivityScheduler>);

// SAFETY: the scheduler's methods may be called from any thread; it is
// only scheduled, asked whether to defer and invalidated.
unsafe impl Send for Activity {}
// SAFETY: as above.
unsafe impl Sync for Activity {}

/// The activities scheduled, by task id.
static ACTIVITIES: Mutex<Vec<(String, std::sync::Arc<Activity>)>> = Mutex::new(Vec::new());

fn activities() -> MutexGuard<'static, Vec<(String, std::sync::Arc<Activity>)>> {
    ACTIVITIES.lock().unwrap_or_else(|e| e.into_inner())
}

/// The completion handler an activity's run was given.
struct Completion(RcBlock<dyn Fn(NSBackgroundActivityResult)>);

// SAFETY: the scheduler's completion handler may be called once from any
// thread.
unsafe impl Send for Completion {}

/// The least interval the scheduler is given.
const MINIMUM: Duration = Duration::from_secs(1);

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn schedule(&self, request: &Request) -> Reply<()> {
        self.cancel(&request.id);
        let activity = NSBackgroundActivityScheduler::initWithIdentifier(
            NSBackgroundActivityScheduler::alloc(),
            &NSString::from_str(&request.id),
        );
        let interval = request.interval.unwrap_or(request.delay).max(MINIMUM);
        activity.setRepeats(request.interval.is_some());
        activity.setInterval(interval.as_secs_f64());
        if request.interval.is_none() {
            // Once, within the delay.
            activity.setTolerance(interval.as_secs_f64() / 2.0);
        }
        let activity = std::sync::Arc::new(Activity(activity));
        let id = request.id.clone();
        let held = activity.clone();
        let block = RcBlock::new(move |completion: NSBackgroundActivityCompletionHandler| {
            // SAFETY: the scheduler passes a valid block, copied here to be
            // called after this one returns.
            let Some(completion) = (unsafe { RcBlock::copy(completion) }) else {
                return;
            };
            let completion = Completion(completion);
            let deferring = held.clone();
            let asking = held.clone();
            let (task, _expiry) = Task::with_check(
                &id,
                move |success| {
                    let result = if !success && deferring.0.shouldDefer() {
                        NSBackgroundActivityResult::Deferred
                    } else {
                        NSBackgroundActivityResult::Finished
                    };
                    let completion = completion;
                    completion.0.call((result,));
                },
                Some(Box::new(move || asking.0.shouldDefer())),
            );
            task::run(task);
        });
        // SAFETY: the block may run on any queue; everything it holds may be
        // used and released from any thread.
        unsafe { activity.0.scheduleWithBlock(&block) };
        activities().push((request.id.clone(), activity));
        Reply::ready(Ok(()))
    }

    pub(crate) fn cancel(&self, id: &str) {
        let mut activities = activities();
        activities.retain(|(known, activity)| {
            let keep = known != id;
            if !keep {
                activity.0.invalidate();
            }
            keep
        });
    }

    pub(crate) fn cancel_all(&self) {
        for (_, activity) in activities().drain(..) {
            activity.0.invalidate();
        }
    }
}

pub(crate) fn registered(_id: &str) {}
