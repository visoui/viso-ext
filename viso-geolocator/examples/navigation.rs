//! Where the permission stands, a request, one fix, then a watch that
//! follows the device until a few fixes came, adding up the distance as a
//! trip meter would: `cargo run --example navigation`. With `status` as its
//! argument it only prints where the permission and the service stand.
//!
//! On macOS and iOS the system asks only an app whose bundle names why it
//! locates; a bare program's request answers `Unsupported`.

use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context, Poll, Wake, Waker};
use std::thread::{self, Thread};

use viso_geolocator::{Geolocator, LocationAccuracy, LocationSettings, PermissionState, Position};

struct Unpark(Thread);

impl Wake for Unpark {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait for `future` on this thread.
fn block_on<F: Future>(future: F) -> F::Output {
    let waker = Waker::from(Arc::new(Unpark(thread::current())));
    let mut cx = Context::from_waker(&waker);
    let mut future = pin!(future);
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut cx) {
            return output;
        }
        thread::park();
    }
}

fn print(label: &str, position: &Position) {
    println!(
        "{label}: {:.6}, {:.6} within {:.0} m, altitude {:?}, speed {:?}, mocked {}",
        position.latitude,
        position.longitude,
        position.accuracy,
        position.altitude,
        position.speed,
        position.is_mocked
    );
}

fn main() {
    let geolocator = Geolocator::new();
    println!("permission: {:?}", block_on(geolocator.permission()));
    println!(
        "service enabled: {:?}",
        block_on(geolocator.service_enabled())
    );
    if std::env::args().nth(1).as_deref() == Some("status") {
        return;
    }
    let asked = block_on(geolocator.request_permission());
    println!("request: {asked:?}");
    if asked != Ok(PermissionState::Granted) {
        return;
    }
    println!(
        "last known: {:?}",
        block_on(geolocator.last_known_position())
    );
    match block_on(geolocator.current_position(LocationAccuracy::High)) {
        Ok(position) => print("one fix", &position),
        Err(error) => println!("one fix: {error}"),
    }

    let mut watch = geolocator.watch_position(LocationSettings {
        accuracy: LocationAccuracy::BestForNavigation,
        distance_filter: 5.0,
    });
    let (mut previous, mut travelled, mut fixes) = (None::<Position>, 0.0, 0);
    while fixes < 5 {
        match block_on(watch.next()) {
            Some(Ok(position)) => {
                fixes += 1;
                if let Some(previous) = previous {
                    travelled += previous.distance_to(&position);
                }
                print(&format!("watch, {travelled:.0} m travelled"), &position);
                previous = Some(position);
            }
            Some(Err(error)) => println!("watch: {error}"),
            None => {
                println!("watch ended");
                break;
            }
        }
    }
}
