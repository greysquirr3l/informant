//! Agent runtime assembly: the `informant agent` process.
//!
//! One process serves the daemon-facing gRPC socket, prompts through desktop
//! notifications (or the prompt window), records history in SQLite, serves the
//! window IPC socket, hosts the tray when a host exists, and shuts down
//! cleanly. It never initialises GPUI, wgpu or any display stack: windows are
//! separate processes launched through the window launcher.
//!
//! Everything long-lived is owned: each timer and background loop keeps its
//! `JoinHandle`, the history store is owned by one task, and shutdown cancels
//! every task, flushes history and releases the sockets this process bound.

#![expect(
    clippy::redundant_pub_crate,
    reason = "the agent runtime is crate-private; pub(crate) keeps its API inside the crate"
)]

mod clock;
mod config;
mod core;
mod history;
mod ports;
mod profiles;
mod runtime;
mod sound;
mod state;
mod tasks;
#[cfg(feature = "tray")]
mod tray;

#[cfg(test)]
mod tests;

pub(crate) use runtime::run;

/// Default daemon-facing socket when `informant agent` is not socket-activated
/// and `--socket` is not given. Matches `packaging/informant.socket`.
pub(crate) const DEFAULT_DAEMON_SOCKET: &str = "/tmp/osui.sock";
