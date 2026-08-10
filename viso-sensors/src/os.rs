//! Platform dispatch.
//!
//! Selects the backend at compile time. Android has every sensor; iOS the
//! motion sensors; Windows and Linux the ambient light sensor. What a platform
//! lacks comes from the `unsupported` backend, which is also the authoritative
//! definition of the contract every backend must satisfy.

cfg_if::cfg_if! {
    if #[cfg(target_os = "android")] {
        mod android;
        pub(crate) use android::*;
    } else if #[cfg(target_os = "ios")] {
        mod ios;
        mod unsupported;
        pub(crate) use ios::*;
        pub(crate) use unsupported::watch_light;
    } else if #[cfg(any(target_os = "windows", target_os = "linux"))] {
        #[cfg(target_os = "windows")]
        mod windows;
        #[cfg(target_os = "windows")]
        pub(crate) use windows::watch_light;
        #[cfg(target_os = "linux")]
        mod linux;
        #[cfg(target_os = "linux")]
        pub(crate) use linux::watch_light;
        mod unsupported;
        pub(crate) use unsupported::{
            watch_accelerometer, watch_barometer, watch_gyroscope, watch_magnetometer,
            watch_user_accelerometer,
        };
    } else {
        mod unsupported;
        pub(crate) use unsupported::*;
    }
}
