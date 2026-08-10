//! Schedules a task to run once, then waits for the system to run it and
//! prints what happened: `cargo run --example schedule`. With `every` it
//! asks for a run every 10 seconds and prints the first three. Runs where
//! the system runs work for a running app (macOS); elsewhere it prints why
//! it cannot.

use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use viso_background::{Request, Scheduler, Task};

const ID: &str = "dev.viso.background.example";

/// Where each run is reported.
static RUNS: OnceLock<Mutex<mpsc::Sender<String>>> = OnceLock::new();

fn work(task: Task) {
    let line = format!("ran {} (expired: {})", task.id(), task.is_expired());
    if let Some(runs) = RUNS.get() {
        let _ = runs.lock().unwrap().send(line);
    }
    task.complete(true);
}

viso_background::tasks! {
    ID => work,
}

fn main() {
    let (sender, runs) = mpsc::channel();
    let _ = RUNS.set(Mutex::new(sender));
    let every = std::env::args().nth(1).as_deref() == Some("every");
    let request = if every {
        Request::new(ID).every(Duration::from_secs(10))
    } else {
        Request::new(ID).after(Duration::from_secs(2))
    };
    let scheduler = Scheduler::new();
    let started = Instant::now();
    let mut reply = scheduler.schedule(&request);
    let answer = loop {
        if let Some(answer) = reply.try_take() {
            break answer;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    println!("schedule: {answer:?}");
    if answer.is_err() {
        return;
    }
    for _ in 0..if every { 3 } else { 1 } {
        match runs.recv_timeout(Duration::from_secs(120)) {
            Ok(line) => println!("{line} after {:?}", started.elapsed()),
            Err(_) => {
                println!("the system ran nothing within two minutes");
                break;
            }
        }
    }
    scheduler.cancel(ID);
}
