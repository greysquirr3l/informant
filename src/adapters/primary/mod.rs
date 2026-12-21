//! Primary (driving) adapters: CLI, gRPC server, UI. They call into the
//! application layer.

pub(crate) mod agent;
pub mod blocklist_scheduler;
pub mod cli;
pub mod grpc;
#[cfg(feature = "gui")]
pub mod gui;
pub mod ipc;
pub mod notification_actions;
#[cfg(feature = "tray")]
pub mod tray;
