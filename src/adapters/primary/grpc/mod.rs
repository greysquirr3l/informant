//! gRPC server adapter: the `UI` service the daemon dials.

mod alert;
mod convert;
mod error;
mod link_stream;
mod notification;
mod pb;
mod server;
mod service;
mod socket;
mod stats;
mod subscribe;

pub use alert::AlertError;
pub use error::ConvertError;
pub use server::{ServeError, ServerHandle, serve};
pub use service::UiService;
pub use socket::{SocketError, activation_fd, bind, from_activation};

// The `Notifications` stream is shared with the daemon-link adapter, which
// writes these messages but must not know the rest of the generated code.
pub(in crate::adapters) use notification::{notification_for, reply_result};
pub(in crate::adapters) use pb::{Notification, NotificationReply};

#[cfg(test)]
mod tests;
