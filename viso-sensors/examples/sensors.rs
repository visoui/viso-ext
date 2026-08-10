//! A tiny CLI that streams every sensor for a few readings and prints them.
//!
//! It starts each of the six sensor streams, forwards their readings back to
//! `main` over a channel, and stops once a handful have arrived (or after a
//! short idle timeout). Sensors the device lacks are reported and skipped.
//!
//! Run with:
//! ```sh
//! cargo run --example sensors
//! ```
//!
//! Note: outside Android and iOS the motion sensors return
//! [`viso_sensors::Error::Unsupported`], and ambient light is read only on
//! Android, Windows and Linux; each stream that cannot start is reported.

use std::sync::mpsc;
use std::time::Duration;

use viso_sensors::{
    SensorInterval, Subscription, watch_accelerometer, watch_barometer, watch_gyroscope,
    watch_light, watch_magnetometer, watch_user_accelerometer,
};

/// Stop after this many readings across all streams.
const READINGS_WANTED: usize = 25;

/// One line of output from any sensor stream.
enum Reading {
    Vector {
        label: &'static str,
        x: f64,
        y: f64,
        z: f64,
        timestamp: i64,
    },
    Scalar {
        label: &'static str,
        value: f64,
        unit: &'static str,
        timestamp: i64,
    },
}

fn main() {
    let (tx, rx) = mpsc::channel::<Reading>();
    let interval = SensorInterval::UI;

    // Keep every successfully-started stream alive for the duration of `main`.
    let mut subscriptions: Vec<Subscription> = Vec::new();

    // Accelerometer (m/s², includes gravity).
    start_vector(
        &mut subscriptions,
        "accelerometer",
        watch_accelerometer(interval, {
            let tx = tx.clone();
            move |e| forward_vector(&tx, "accelerometer", e.x, e.y, e.z, e.timestamp)
        }),
    );

    // User accelerometer (m/s², gravity removed).
    start_vector(
        &mut subscriptions,
        "user-accelerometer",
        watch_user_accelerometer(interval, {
            let tx = tx.clone();
            move |e| forward_vector(&tx, "user-accelerometer", e.x, e.y, e.z, e.timestamp)
        }),
    );

    // Gyroscope (rad/s).
    start_vector(
        &mut subscriptions,
        "gyroscope",
        watch_gyroscope(interval, {
            let tx = tx.clone();
            move |e| forward_vector(&tx, "gyroscope", e.x, e.y, e.z, e.timestamp)
        }),
    );

    // Magnetometer (µT).
    start_vector(
        &mut subscriptions,
        "magnetometer",
        watch_magnetometer(interval, {
            let tx = tx.clone();
            move |e| forward_vector(&tx, "magnetometer", e.x, e.y, e.z, e.timestamp)
        }),
    );

    // Barometer (hPa).
    match watch_barometer(interval, {
        let tx = tx.clone();
        move |e| {
            let _ = tx.send(Reading::Scalar {
                label: "barometer",
                value: e.pressure,
                unit: "hPa",
                timestamp: e.timestamp,
            });
        }
    }) {
        Ok(subscription) => subscriptions.push(subscription),
        Err(err) => println!("barometer: {err}"),
    }

    // Ambient light (lux).
    match watch_light(interval, {
        let tx = tx.clone();
        move |e| {
            let _ = tx.send(Reading::Scalar {
                label: "light",
                value: e.lux,
                unit: "lx",
                timestamp: e.timestamp,
            });
        }
    }) {
        Ok(subscription) => subscriptions.push(subscription),
        Err(err) => println!("light: {err}"),
    }

    // Drop our own sender so the channel closes once every stream stops.
    drop(tx);

    if subscriptions.is_empty() {
        println!("\nno sensor streams available; nothing to read.");
        return;
    }

    println!("\nstreaming up to {READINGS_WANTED} readings (Ctrl-C to quit)...");
    let mut received = 0;
    while received < READINGS_WANTED {
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(reading) => {
                print_reading(&reading);
                received += 1;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                println!("no readings for 10s; giving up");
                break;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    // Dropping the subscriptions stops the streams and releases platform
    // resources.
    drop(subscriptions);
    println!("\ndone.");
}

/// Pushes a started stream, or prints why it couldn't start.
fn start_vector(
    subscriptions: &mut Vec<Subscription>,
    label: &str,
    result: viso_sensors::Result<Subscription>,
) {
    match result {
        Ok(subscription) => subscriptions.push(subscription),
        Err(err) => println!("{label}: {err}"),
    }
}

/// Forwards a vector reading to `main`, ignoring a closed channel.
fn forward_vector(
    tx: &mpsc::Sender<Reading>,
    label: &'static str,
    x: f64,
    y: f64,
    z: f64,
    timestamp: i64,
) {
    let _ = tx.send(Reading::Vector {
        label,
        x,
        y,
        z,
        timestamp,
    });
}

fn print_reading(reading: &Reading) {
    match reading {
        Reading::Vector {
            label,
            x,
            y,
            z,
            timestamp,
        } => println!("{label:>18}: x={x:8.3} y={y:8.3} z={z:8.3}  @{timestamp}"),
        Reading::Scalar {
            label,
            value,
            unit,
            timestamp,
        } => println!("{label:>18}: {value:8.3} {unit:<3}           @{timestamp}"),
    }
}
