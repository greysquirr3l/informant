//! Local IPC server: the unix socket windows use to read live state and send
//! commands to the agent. Wire types live in `application::ipc`.

mod framing;
mod replay;
mod server;
mod socket;
mod subscribers;

pub use server::{IpcConfig, IpcHandle, MAX_CONNECTIONS, serve};
pub use socket::{bind_private, socket_path};
pub use subscribers::{Full, MAX_SUBSCRIBERS, QUEUE_CAPACITY, Subscribers, Subscription};

#[cfg(test)]
mod tests;
