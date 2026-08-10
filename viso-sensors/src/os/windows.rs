//! Windows: the ambient light sensor through WinRT's `LightSensor`.
//!
//! The current reading is reported first, then each `ReadingChanged` event;
//! the report interval asked for is the one given, raised to the sensor's
//! minimum.

use std::sync::Mutex;

use windows::Devices::Sensors::{
    LightSensor, LightSensorReading, LightSensorReadingChangedEventArgs,
};
use windows::Foundation::TypedEventHandler;
use windows::core::Ref;

use crate::{Error, LightCallback, LightEvent, Result, SensorInterval, Subscription};

/// 100 ns ticks from 1601-01-01 to the Unix epoch.
const TICKS_TO_1970: i64 = 116_444_736_000_000_000;

pub(crate) fn watch_light(
    interval: SensorInterval,
    on_event: LightCallback,
) -> Result<Subscription> {
    let sensor =
        LightSensor::GetDefault().map_err(|_| Error::SensorUnavailable("Light".to_owned()))?;
    let minimum = sensor.MinimumReportInterval().unwrap_or(0);
    let wanted = interval.as_micros().div_ceil(1000);
    sensor.SetReportInterval(wanted.max(minimum))?;

    let on_event = Mutex::new(on_event);
    if let Ok(reading) = sensor.GetCurrentReading()
        && let Some(event) = event_of(&reading)
    {
        (on_event.lock().unwrap_or_else(|e| e.into_inner()))(event);
    }
    let handler = TypedEventHandler::<LightSensor, LightSensorReadingChangedEventArgs>::new(
        move |_sensor, args: Ref<LightSensorReadingChangedEventArgs>| {
            if let Some(args) = args.as_ref()
                && let Ok(reading) = args.Reading()
                && let Some(event) = event_of(&reading)
            {
                (on_event.lock().unwrap_or_else(|e| e.into_inner()))(event);
            }
            Ok(())
        },
    );
    let token = sensor.ReadingChanged(&handler)?;
    Ok(Subscription::new(move || {
        let _ = sensor.RemoveReadingChanged(token);
        // Zero hands the interval back to the sensor's default.
        let _ = sensor.SetReportInterval(0);
    }))
}

fn event_of(reading: &LightSensorReading) -> Option<LightEvent> {
    let lux = reading.IlluminanceInLux().ok()? as f64;
    let ticks = reading.Timestamp().ok()?.UniversalTime;
    Some(LightEvent {
        lux,
        timestamp: (ticks - TICKS_TO_1970) / 10,
    })
}
