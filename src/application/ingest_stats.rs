//! Use case: take the statistics the daemon sends with every `Ping`.
//!
//! Counters feed an in-memory snapshot (tray, monitor); the events are
//! connections that matched a rule and go to the history. The daemon clears
//! its event list whether or not the call succeeds, so the handler never
//! blocks: the sink must queue and return.

use crate::application::record_event::NewEvent;

/// The counters from one `Ping`, without the per-key maps (the daemon's
/// by-host/by-port tables are capped at 25 entries and add nothing the
/// history does not already know).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StatsSnapshot {
    /// Daemon version string.
    pub daemon_version: String,
    /// Loaded rule count.
    pub rules: u64,
    /// Daemon uptime in seconds.
    pub uptime_secs: u64,
    /// DNS responses seen since daemon start.
    pub dns_responses: u64,
    /// Connections seen since daemon start.
    pub connections: u64,
    /// Connections ignored since daemon start.
    pub ignored: u64,
    /// Connections accepted since daemon start.
    pub accepted: u64,
    /// Connections dropped since daemon start.
    pub dropped: u64,
    /// Rule hits since daemon start.
    pub rule_hits: u64,
    /// Rule misses since daemon start.
    pub rule_misses: u64,
    /// Events in this `Ping` that could not be parsed and were skipped.
    pub skipped_events: u32,
}

/// Where statistics go.
pub trait StatsSink {
    /// Accept one `Ping`'s worth of data. Must not block or do I/O;
    /// implementations forward to bounded channels and count what they drop.
    fn ingest(&self, stats: StatsSnapshot, events: Vec<NewEvent>);
}

/// Handler for incoming statistics.
#[derive(Debug)]
pub struct IngestStats<S: StatsSink> {
    sink: S,
}

impl<S: StatsSink> IngestStats<S> {
    /// Wrap a sink.
    pub const fn new(sink: S) -> Self {
        Self { sink }
    }

    /// Hand one `Ping`'s statistics to the sink.
    pub fn handle(&self, stats: StatsSnapshot, events: Vec<NewEvent>) {
        self.sink.ingest(stats, events);
    }
}
