//! Running the gRPC server on a bound listener, with an owned task and a
//! bounded shutdown.

use std::time::Duration;

use thiserror::Error;
use tokio::net::UnixListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::codec::CompressionEncoding;
use tonic::transport::Server;

use super::authority::AuthorityRepair;
use super::pb::ui_server::{Ui, UiServer};
use crate::adapters::secondary::daemon_link::DaemonLinkAdapter;

/// Largest request body, after gzip. A `Ping` carries up to 250 events with
/// full process environments (protocol.md 4.3), which can pass tonic's 4 MiB
/// default; this also bounds how far a gzip bomb can inflate.
const MAX_REQUEST_BYTES: usize = 8 << 20;

/// How the server ended abnormally.
#[derive(Debug, Error)]
pub enum ServeError {
    /// The transport failed.
    #[error("grpc transport: {0}")]
    Transport(String),
    /// The server task panicked or was cancelled.
    #[error("server task failed: {0}")]
    Task(String),
}

/// Owns the server task. Dropping it aborts the task.
#[derive(Debug)]
pub struct ServerHandle {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<Result<(), ServeError>>>,
    link: DaemonLinkAdapter,
}

impl ServerHandle {
    /// Stop accepting, let open calls finish for up to `grace`, then abort
    /// whatever is left (a `Notifications` stream never ends on its own).
    ///
    /// # Errors
    /// Returns the transport error if the server had already failed.
    pub async fn shutdown(mut self, grace: Duration) -> Result<(), ServeError> {
        if let Some(signal) = self.shutdown.take() {
            // The task may have ended already; the result below says why.
            let _ = signal.send(());
        }
        let Some(mut task) = self.task.take() else {
            return Ok(());
        };
        let result = if let Ok(joined) = tokio::time::timeout(grace, &mut task).await {
            joined.map_err(|e| ServeError::Task(e.to_string()))?
        } else {
            task.abort();
            Ok(())
        };
        self.link.detach_all();
        result
    }

    /// True once the server task has finished.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
        self.link.detach_all();
    }
}

/// Serve `service` on `listener` until the returned handle is shut down.
/// Must run inside a tokio runtime. Reconnects need no care here: each
/// `Notifications` stream attaches and detaches the daemon link itself.
pub fn serve<T>(listener: UnixListener, service: T, link: DaemonLinkAdapter) -> ServerHandle
where
    T: Ui,
{
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let svc = UiServer::new(service)
        .accept_compressed(CompressionEncoding::Gzip)
        .max_decoding_message_size(MAX_REQUEST_BYTES);
    // Every accepted stream gets its `:authority` repaired: see `authority`.
    let incoming =
        UnixListenerStream::new(listener).map(|accepted| accepted.map(AuthorityRepair::new));
    let task = tokio::spawn(async move {
        Server::builder()
            .add_service(svc)
            .serve_with_incoming_shutdown(incoming, async {
                // Sender dropped counts as a shutdown request too.
                let _ = shutdown_rx.await;
            })
            .await
            .map_err(|e| ServeError::Transport(e.to_string()))
    });
    ServerHandle {
        shutdown: Some(shutdown_tx),
        task: Some(task),
        link,
    }
}
