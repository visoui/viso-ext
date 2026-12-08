//! The `log` crate's records kept as a crash report's last lines.

use log::{LevelFilter, Log, Metadata, Record};

/// A logger keeping each record as a [`breadcrumb`](crate::breadcrumb),
/// and passing it on to the logger the app had, if any.
///
/// ```ignore
/// viso_crash::Logger::new(log::LevelFilter::Info).init()?;
/// ```
pub struct Logger {
    level: LevelFilter,
    inner: Option<Box<dyn Log>>,
}

impl Logger {
    /// Keeps the records of `level` and above.
    pub fn new(level: LevelFilter) -> Logger {
        Logger { level, inner: None }
    }

    /// Also passes each record to `inner`, such as the app's own logger.
    pub fn forward(mut self, inner: impl Log + 'static) -> Logger {
        self.inner = Some(Box::new(inner));
        self
    }

    /// Makes it the `log` crate's logger.
    pub fn init(self) -> Result<(), log::SetLoggerError> {
        let level = self.level;
        log::set_boxed_logger(Box::new(self))?;
        log::set_max_level(level);
        Ok(())
    }
}

impl Log for Logger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.level
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        crate::breadcrumb(format!(
            "{} {}: {}",
            record.level(),
            record.target(),
            record.args()
        ));
        if let Some(inner) = &self.inner {
            inner.log(record);
        }
    }

    fn flush(&self) {
        if let Some(inner) = &self.inner {
            inner.flush();
        }
    }
}
