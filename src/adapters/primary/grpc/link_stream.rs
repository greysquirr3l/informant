//! The response stream of one `Notifications` call.
//!
//! It is both directions in one `Stream`: polling it drains the daemon's
//! replies into the link and yields our queued notifications. Because no task
//! is involved, there is nothing to own or cancel; dropping the stream (the
//! daemon hung up, or the server is shutting down) detaches the link.

use std::pin::Pin;
use std::task::{Context, Poll};

use tokio::sync::mpsc;
use tokio_stream::Stream;
use tonic::{Status, Streaming};

use super::pb;
use crate::adapters::secondary::daemon_link::{Attachment, DaemonLinkAdapter};

/// Replies handled per poll before yielding, so a chatty daemon cannot starve
/// the outbound side.
const REPLIES_PER_POLL: usize = 16;

/// See the module documentation.
#[derive(Debug)]
pub(super) struct LinkStream {
    inbound: Streaming<pb::NotificationReply>,
    outbound: mpsc::Receiver<pb::Notification>,
    link: DaemonLinkAdapter,
    generation: u64,
}

impl LinkStream {
    pub(super) fn new(
        inbound: Streaming<pb::NotificationReply>,
        attachment: Attachment,
        link: DaemonLinkAdapter,
    ) -> Self {
        Self {
            inbound,
            outbound: attachment.outbound,
            link,
            generation: attachment.generation,
        }
    }
}

impl Stream for LinkStream {
    type Item = Result<pb::Notification, Status>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let mut drained_all = true;
        for _ in 0..REPLIES_PER_POLL {
            match Pin::new(&mut this.inbound).poll_next(cx) {
                Poll::Ready(Some(Ok(reply))) => this.link.on_reply(&reply),
                // The daemon closed the stream or it failed: end ours too.
                Poll::Ready(Some(Err(_)) | None) => return Poll::Ready(None),
                Poll::Pending => {
                    drained_all = false;
                    break;
                }
            }
        }
        if drained_all {
            cx.waker().wake_by_ref();
        }
        match this.outbound.poll_recv(cx) {
            Poll::Ready(Some(notification)) => Poll::Ready(Some(Ok(notification))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for LinkStream {
    fn drop(&mut self) {
        self.link.detach(self.generation);
    }
}
