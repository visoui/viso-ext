//! Linux: the ambient light sensor through `iio-sensor-proxy`
//! (`net.hadess.SensorProxy` on the system bus), which GNOME and KDE run on
//! devices with industrial-I/O sensors.
//!
//! The stream claims the light sensor, which starts the proxy reading it,
//! and releases it when the subscription drops. A thread of its own reads
//! the proxy's `LightLevel`, which the bus keeps current, once per interval
//! and reports each change.

use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use zbus::blocking::{Connection, Proxy};

use crate::{Error, LightCallback, LightEvent, Result, SensorInterval, Subscription};

const DEST: &str = "net.hadess.SensorProxy";
const PATH: &str = "/net/hadess/SensorProxy";
const IFACE: &str = "net.hadess.SensorProxy";

/// The shortest gap between two reads of the level.
const MIN_PERIOD: Duration = Duration::from_millis(50);

fn platform(error: impl std::fmt::Display) -> Error {
    Error::Platform(error.to_string())
}

pub(crate) fn watch_light(
    interval: SensorInterval,
    mut on_event: LightCallback,
) -> Result<Subscription> {
    let connection = Connection::system().map_err(platform)?;
    let proxy = Proxy::new(&connection, DEST, PATH, IFACE).map_err(platform)?;
    // No proxy on the bus is a device without a sensor service.
    let has: bool = proxy
        .get_property("HasAmbientLight")
        .map_err(|_| Error::SensorUnavailable("Light".to_owned()))?;
    if !has {
        return Err(Error::SensorUnavailable("Light".to_owned()));
    }
    proxy.call_method("ClaimLight", &()).map_err(platform)?;

    let period = Duration::from_micros(interval.as_micros().into()).max(MIN_PERIOD);
    let (stop, stopped) = mpsc::channel::<()>();
    let spawned = std::thread::Builder::new()
        .name("viso-sensors-light".into())
        .spawn(move || {
            let mut last = None;
            loop {
                if let Ok(level) = proxy.get_property::<f64>("LightLevel")
                    && last != Some(level)
                {
                    last = Some(level);
                    on_event(LightEvent {
                        lux: level,
                        timestamp: now_micros(),
                    });
                }
                match stopped.recv_timeout(period) {
                    Err(RecvTimeoutError::Timeout) => {}
                    _ => break,
                }
            }
            let _ = proxy.call_method("ReleaseLight", &());
        });
    if let Err(error) = spawned {
        return Err(platform(error));
    }
    Ok(Subscription::new(move || {
        let _ = stop.send(());
    }))
}

fn now_micros() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_micros() as i64)
}
