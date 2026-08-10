//! iOS, tvOS and visionOS: BackgroundTasks' `BGTaskScheduler`.
//!
//! Each id is registered with the scheduler the first time the app
//! registers it, which must happen before the app finishes launching; the
//! scheduler then launches the app for it, in the background, and runs the
//! handler on a queue of its own. A request is an app refresh, or a
//! processing task for lengthy work; neither repeats, so a request with an
//! interval is kept in the user defaults and submitted again each time the
//! task starts.

use std::panic::AssertUnwindSafe;
use std::ptr::NonNull;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::Retained;
use objc2_background_tasks::{
    BGAppRefreshTaskRequest, BGProcessingTaskRequest, BGTask, BGTaskRequest, BGTaskScheduler,
    BGTaskSchedulerErrorCode, BGTaskSchedulerErrorDomain,
};
use objc2_foundation::{NSDate, NSError, NSString, NSUserDefaults};
use viso_common::{Reply, ServiceError, ServiceResult};

use crate::{Network, Request, Task, task};

/// Where a repeating request is kept, under the task's id.
const KEPT: &str = "viso-background.";

/// What the scheduler said to each id's registration.
static REGISTRATIONS: Mutex<Vec<(String, Result<(), String>)>> = Mutex::new(Vec::new());

fn registrations() -> MutexGuard<'static, Vec<(String, Result<(), String>)>> {
    REGISTRATIONS.lock().unwrap_or_else(|e| e.into_inner())
}

/// A task the scheduler launched, shared with the thread that completes it.
struct Launched(Retained<BGTask>);

// SAFETY: a task may be completed, and its expiration handler set, from any
// thread.
unsafe impl Send for Launched {}
// SAFETY: as above.
unsafe impl Sync for Launched {}

pub(crate) fn registered(id: &str) {
    let owned = id.to_owned();
    let handler = RcBlock::new(move |task: NonNull<BGTask>| launch(&owned, task));
    // SAFETY: the shared scheduler, given a block it may run on its own
    // queue; registering after launch raises, which is caught.
    let answer = objc2::exception::catch(AssertUnwindSafe(|| unsafe {
        BGTaskScheduler::sharedScheduler().registerForTaskWithIdentifier_usingQueue_launchHandler(
            &NSString::from_str(id),
            None,
            &handler,
        )
    }));
    let outcome = match answer {
        Ok(true) => Ok(()),
        Ok(false) => Err(format!(
            "`{id}` is not listed under BGTaskSchedulerPermittedIdentifiers in the app's Info.plist"
        )),
        Err(exception) => Err(format!(
            "`{id}` was registered after the app finished launching ({}): register it with \
             `viso_background::tasks!`",
            exception.map_or_else(|| "an exception".to_owned(), |e| e.to_string())
        )),
    };
    registrations().push((id.to_owned(), outcome));
}

/// The scheduler started the task `id`.
fn launch(id: &str, task: NonNull<BGTask>) {
    // SAFETY: the scheduler passes a live task, retained here for as long
    // as the run needs it.
    let Some(task) = (unsafe { Retained::retain(task.as_ptr()) }) else {
        return;
    };
    if let Some(request) = kept(id) {
        // The next run, an interval from now.
        let next = Request {
            delay: request.interval.unwrap_or_default(),
            ..request
        };
        let _ = submit(&next);
    }
    let launched = Arc::new(Launched(task));
    let finishing = launched.clone();
    let (run, expiry) = Task::new(id, move |success| {
        // SAFETY: completing the task the scheduler launched, once.
        unsafe { finishing.0.setTaskCompletedWithSuccess(success) };
    });
    let expire = RcBlock::new(move || expiry.expire());
    // SAFETY: the task keeps the block until it completes or expires.
    unsafe { launched.0.setExpirationHandler(Some(&expire)) };
    task::run(run);
}

pub(crate) struct System;

impl System {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn schedule(&self, request: &Request) -> Reply<()> {
        let registration = registrations()
            .iter()
            .find(|(id, _)| *id == request.id)
            .map(|(_, outcome)| outcome.clone());
        if let Some(Err(reason)) = registration {
            return Reply::err(ServiceError::Failed(reason));
        }
        let submitted = submit(request);
        if submitted.is_ok() {
            keep(request);
        }
        Reply::ready(submitted)
    }

    pub(crate) fn cancel(&self, id: &str) {
        // SAFETY: the shared scheduler; an id with no request is ignored.
        unsafe {
            BGTaskScheduler::sharedScheduler()
                .cancelTaskRequestWithIdentifier(&NSString::from_str(id))
        };
        forget(id);
    }

    pub(crate) fn cancel_all(&self) {
        // SAFETY: the shared scheduler.
        unsafe { BGTaskScheduler::sharedScheduler().cancelAllTaskRequests() };
        for (id, _) in registrations().iter() {
            forget(id);
        }
    }
}

fn submit(request: &Request) -> ServiceResult<()> {
    let id = NSString::from_str(&request.id);
    // SAFETY: new requests for a registered id, configured before they are
    // submitted to the shared scheduler.
    unsafe {
        let submitted: Retained<BGTaskRequest> = if request.processing {
            let processing =
                BGProcessingTaskRequest::initWithIdentifier(BGProcessingTaskRequest::alloc(), &id);
            processing.setRequiresNetworkConnectivity(request.network != Network::None);
            processing.setRequiresExternalPower(request.charging);
            Retained::into_super(processing)
        } else {
            Retained::into_super(BGAppRefreshTaskRequest::initWithIdentifier(
                BGAppRefreshTaskRequest::alloc(),
                &id,
            ))
        };
        if request.delay > Duration::ZERO {
            let earliest = NSDate::dateWithTimeIntervalSinceNow(request.delay.as_secs_f64());
            submitted.setEarliestBeginDate(Some(&earliest));
        }
        BGTaskScheduler::sharedScheduler()
            .submitTaskRequest_error(&submitted)
            .map_err(|error| failure(&error))
    }
}

/// A scheduler error as a service error.
fn failure(error: &NSError) -> ServiceError {
    // SAFETY: an immutable framework constant.
    let domain = unsafe { BGTaskSchedulerErrorDomain };
    if *error.domain() != *domain {
        return ServiceError::Failed(error.localizedDescription().to_string());
    }
    match BGTaskSchedulerErrorCode(error.code()) {
        // Background App Refresh turned off, or no scheduler (the Simulator).
        BGTaskSchedulerErrorCode::Unavailable => ServiceError::Unsupported,
        BGTaskSchedulerErrorCode::NotPermitted => ServiceError::Failed(
            "the app's Info.plist does not list the task's kind under UIBackgroundModes \
             (fetch for an app refresh, processing for processing)"
                .into(),
        ),
        BGTaskSchedulerErrorCode::TooManyPendingTaskRequests => ServiceError::Failed(
            "too many requests: one app refresh and ten processing tasks at most".into(),
        ),
        _ => ServiceError::Failed(error.localizedDescription().to_string()),
    }
}

fn key(id: &str) -> Retained<NSString> {
    NSString::from_str(&format!("{KEPT}{id}"))
}

/// Keep a repeating request, to submit again when it runs; forget a
/// one-off.
fn keep(request: &Request) {
    let Some(interval) = request.interval else {
        forget(&request.id);
        return;
    };
    let network = match request.network {
        Network::None => 0,
        Network::Any => 1,
        Network::Unmetered => 2,
    };
    let value = NSString::from_str(&format!(
        "{} {network} {} {}",
        interval.as_secs(),
        u8::from(request.charging),
        u8::from(request.processing)
    ));
    // SAFETY: a string stored under a string key.
    unsafe {
        NSUserDefaults::standardUserDefaults().setObject_forKey(Some(&value), &key(&request.id))
    };
}

fn forget(id: &str) {
    NSUserDefaults::standardUserDefaults().removeObjectForKey(&key(id));
}

/// The repeating request kept for `id`.
fn kept(id: &str) -> Option<Request> {
    let value = NSUserDefaults::standardUserDefaults()
        .stringForKey(&key(id))?
        .to_string();
    let mut fields = value.split(' ').map(|f| f.parse::<u64>().ok());
    let interval = fields.next()??;
    let network = match fields.next()?? {
        1 => Network::Any,
        2 => Network::Unmetered,
        _ => Network::None,
    };
    let charging = fields.next()?? != 0;
    let processing = fields.next()?? != 0;
    Some(Request {
        id: id.to_owned(),
        delay: Duration::ZERO,
        interval: Some(Duration::from_secs(interval)),
        network,
        charging,
        processing,
    })
}
