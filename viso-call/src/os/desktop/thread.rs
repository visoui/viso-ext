//! The home thread, where the app has threads: one for the process, made
//! with the first call rung, which makes the notifier and runs the
//! requests handed to it in order, for as long as the process runs. On
//! Windows it runs a message loop too, through which the tray tells the
//! notifier's window of clicks on its balloon; a request handed over wakes
//! the loop with a thread message.

use std::sync::mpsc;

use viso_local_notification::Notifier;

use super::{Home, Job, Ringer};

/// Hands requests to the home thread.
pub(super) struct Courier {
    jobs: mpsc::Sender<Job>,
    /// The thread's id, which its wake-ups are posted to.
    #[cfg(target_os = "windows")]
    thread: u32,
}

impl Courier {
    pub(super) fn send(&self, job: Job) {
        if let Err(mpsc::SendError(job)) = self.jobs.send(job) {
            // The thread is gone.
            job(None);
        } else {
            #[cfg(target_os = "windows")]
            pump::wake(self.thread);
        }
    }
}

/// Starts the home thread of `home`; `None` where no thread can be made.
#[cfg(not(target_os = "windows"))]
pub(super) fn spawn(home: &'static Home) -> Option<Courier> {
    let (jobs, queue) = mpsc::channel::<Job>();
    std::thread::Builder::new()
        .name("viso-call".into())
        .spawn(move || {
            let mut ringer = Ringer::new(Notifier::new(&home.name), home);
            for job in queue {
                job(Some(&mut ringer));
            }
        })
        .ok()?;
    Some(Courier { jobs })
}

/// Starts the home thread of `home`, once its message queue is made;
/// `None` where no thread can be made.
#[cfg(target_os = "windows")]
pub(super) fn spawn(home: &'static Home) -> Option<Courier> {
    let (jobs, queue) = mpsc::channel::<Job>();
    let (ready, started) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("viso-call".into())
        .spawn(move || {
            let _ = ready.send(pump::queue());
            let mut ringer = Ringer::new(Notifier::new(&home.name), home);
            pump::serve(|| {
                while let Ok(job) = queue.try_recv() {
                    job(Some(&mut ringer));
                }
            });
        })
        .ok()?;
    let thread = started.recv().ok()?;
    Some(Courier { jobs, thread })
}

#[cfg(target_os = "windows")]
mod pump {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP,
        WM_USER,
    };

    /// The thread message that says requests are waiting.
    const WAKE: u32 = WM_APP;

    /// Makes this thread's message queue, so messages may be posted to it;
    /// the thread's id.
    pub(super) fn queue() -> u32 {
        let mut message = MSG::default();
        // SAFETY: peeking without removing only makes the queue.
        unsafe {
            let _ = PeekMessageW(&mut message, None, WM_USER, WM_USER, PM_NOREMOVE);
            GetCurrentThreadId()
        }
    }

    /// Wakes the thread `thread` to its requests.
    pub(super) fn wake(thread: u32) {
        // SAFETY: a message without pointers, to a thread with a queue. A
        // thread gone takes no more requests either.
        let _ = unsafe { PostThreadMessageW(thread, WAKE, WPARAM(0), LPARAM(0)) };
    }

    /// Runs `jobs` and dispatches the thread's window messages, in turn,
    /// until the queue ends.
    pub(super) fn serve(mut jobs: impl FnMut()) {
        let mut message = MSG::default();
        loop {
            jobs();
            // SAFETY: `message` is written by the call; every window of the
            // thread was made by it.
            unsafe {
                if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                    return;
                }
                // A thread message wakes the loop to the requests.
                if !message.hwnd.is_invalid() {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}
