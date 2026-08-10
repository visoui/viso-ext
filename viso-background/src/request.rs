//! What a scheduled task asks of the system.

use std::time::Duration;

/// The network a task needs before it runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Network {
    /// Runs online or not.
    #[default]
    None,
    /// Runs once the device is online.
    Any,
    /// Runs once the device is on an unmetered network, Wi-Fi say.
    Unmetered,
}

/// When and under what conditions the system should run a registered task.
///
/// The system treats every condition as a floor: it runs the task no
/// sooner, and at a moment of its own choosing after that, batched with
/// other apps' work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    pub(crate) id: String,
    pub(crate) delay: Duration,
    pub(crate) interval: Option<Duration>,
    pub(crate) network: Network,
    pub(crate) charging: bool,
    pub(crate) processing: bool,
}

impl Request {
    /// Run the task registered as `id` once, as soon as the system lets
    /// it.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            delay: Duration::ZERO,
            interval: None,
            network: Network::None,
            charging: false,
            processing: false,
        }
    }

    /// Run it no sooner than `delay` from now.
    #[must_use]
    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Run it again and again, about every `interval`, until cancelled.
    /// Android runs periodic work at most every 15 minutes, iOS when it
    /// judges the app worth refreshing.
    #[must_use]
    pub fn every(mut self, interval: Duration) -> Self {
        self.interval = Some(interval);
        self
    }

    /// Run it only on `network`.
    #[must_use]
    pub fn network(mut self, network: Network) -> Self {
        self.network = network;
        self
    }

    /// Run it only while the device is charging.
    #[must_use]
    pub fn charging(mut self) -> Self {
        self.charging = true;
        self
    }

    /// Lengthy work, minutes rather than seconds: on iOS a processing
    /// task, which runs while the device is idle, rather than an app
    /// refresh. Elsewhere it changes nothing.
    #[must_use]
    pub fn processing(mut self) -> Self {
        self.processing = true;
        self
    }

    /// The registered task it runs.
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The least time before it runs.
    pub fn delay(&self) -> Duration {
        self.delay
    }

    /// How often it runs again, if it does.
    pub fn interval(&self) -> Option<Duration> {
        self.interval
    }

    /// The network it waits for.
    pub fn required_network(&self) -> Network {
        self.network
    }

    /// Whether it waits for the charger.
    pub fn requires_charging(&self) -> bool {
        self.charging
    }

    /// Whether it is lengthy work.
    pub fn is_processing(&self) -> bool {
        self.processing
    }
}
