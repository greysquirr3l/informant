//! Use case: remember the daemon's state announced by `Subscribe`.
//!
//! The daemon sends its whole rule set, config text and firewall state on
//! every (re)connect. That message is the only way an unprivileged UI learns
//! the rules, so the sink treats each snapshot as authoritative.

use crate::domain::rule::Rule;

/// Most rules the agent keeps in its cache. A daemon with more rules than
/// this is almost certainly misbehaving; the cache never grows past the cap,
/// whichever path fills it (`Subscribe` or `ChangeRule`).
pub const MAX_RULES: usize = 10_000;

/// What a `Subscribe` told us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DaemonSnapshot {
    /// Daemon host name.
    pub hostname: String,
    /// Kernel version (the daemon puts it in `version`).
    pub kernel_version: String,
    /// Whether the daemon's system firewall is running.
    pub firewall_running: bool,
    /// The daemon's config JSON as sent.
    pub config_json: String,
    /// Daemon log level.
    pub log_level: u32,
    /// Rules that parsed; the rest are counted in `skipped_rules`.
    pub rules: Vec<Rule>,
    /// Rules that failed validation and were left out.
    pub skipped_rules: u32,
}

/// Where snapshots go.
pub trait ConfigSink {
    /// Replace the stored snapshot. Must not block.
    fn replace(&self, snapshot: DaemonSnapshot);
}

/// Handler for `Subscribe`.
#[derive(Debug)]
pub struct SyncConfig<S: ConfigSink> {
    sink: S,
}

impl<S: ConfigSink> SyncConfig<S> {
    /// Wrap a sink.
    pub const fn new(sink: S) -> Self {
        Self { sink }
    }

    /// Store the snapshot as the new authoritative state.
    pub fn handle(&self, snapshot: DaemonSnapshot) {
        self.sink.replace(snapshot);
    }
}
