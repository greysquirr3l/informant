//! Use case: keep the alerts the daemon posts (config errors, monitor
//! failures, kernel events).

/// How serious an alert is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertLevel {
    /// Something failed.
    Error,
    /// Something is off but working.
    Warning,
    /// Informational.
    Info,
}

/// An alert reduced to what the agent shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertRecord {
    /// Daemon-chosen id (unix nanoseconds).
    pub id: u64,
    /// Severity.
    pub level: AlertLevel,
    /// Short text, capped by the adapter.
    pub message: String,
}

/// Where alerts go.
pub trait AlertSink {
    /// Accept an alert. Must not block; implementations bound their storage
    /// and drop the oldest entry when full.
    fn push(&self, alert: AlertRecord);
}

/// Handler for `PostAlert`.
#[derive(Debug)]
pub struct RecordAlert<S: AlertSink> {
    sink: S,
}

impl<S: AlertSink> RecordAlert<S> {
    /// Wrap a sink.
    pub const fn new(sink: S) -> Self {
        Self { sink }
    }

    /// Store one alert.
    pub fn handle(&self, alert: AlertRecord) {
        self.sink.push(alert);
    }
}
