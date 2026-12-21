//! Primary (driving) adapters: CLI, gRPC server, UI. They call into the
//! application layer.

pub mod cli;
pub mod grpc;
pub mod ipc;
pub mod notification_actions;
