//! Outbound side of the daemon's `Notifications` stream.
//!
//! The daemon opens the stream; we write [`Notification`]s into it and the
//! daemon answers each with a `NotificationReply` carrying our request id.
//! This adapter hands out the outbound queue to whichever stream is attached,
//! matches replies to waiting callers, and keeps every collection bounded.
//!
//! What removes an entry from `pending`: the reply, the per-request timeout,
//! the caller dropping its future (guard), and the stream ending or being
//! replaced (every waiter then gets [`LinkError::Closed`]).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::adapters::primary::grpc::{
    Notification, NotificationReply, notification_for, reply_result,
};
use crate::application::daemon_link::{ConfigAction, DaemonLink, LinkError, Reply};

/// Request ids start above 10 000: the daemon turns task replies with smaller
/// ids into alerts instead of answers (protocol.md 5.2).
const FIRST_REQUEST_ID: u64 = 10_001;

type Waiter = oneshot::Sender<Result<Reply, LinkError>>;

/// Sizes and timing of the link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkLimits {
    /// How long one request waits for its reply.
    pub request_timeout: Duration,
    /// Maximum requests waiting for a reply at once.
    pub max_pending: usize,
    /// Capacity of the queue feeding the stream.
    pub outbound_capacity: usize,
}

impl Default for LinkLimits {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(5),
            max_pending: 64,
            outbound_capacity: 32,
        }
    }
}

/// What a freshly attached stream reads from.
#[derive(Debug)]
pub(in crate::adapters) struct Attachment {
    /// Identifies this attachment; pass it to [`DaemonLinkAdapter::detach`].
    pub(in crate::adapters) generation: u64,
    /// Notifications to write into the stream.
    pub(in crate::adapters) outbound: mpsc::Receiver<Notification>,
}

#[derive(Debug, Default)]
struct State {
    generation: u64,
    outbound: Option<mpsc::Sender<Notification>>,
    pending: HashMap<u64, Waiter>,
}

impl State {
    fn fail_all(&mut self, error: &LinkError) {
        for (_, waiter) in self.pending.drain() {
            // The caller may have gone already; nothing to tell it then.
            let _ = waiter.send(Err(error.clone()));
        }
    }
}

#[derive(Debug)]
struct Inner {
    limits: LinkLimits,
    state: Mutex<State>,
    next_id: AtomicU64,
    ignored_replies: AtomicU64,
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Removes a pending entry when the caller stops waiting, for any reason.
struct PendingGuard<'a> {
    inner: &'a Inner,
    id: u64,
}

impl Drop for PendingGuard<'_> {
    fn drop(&mut self) {
        self.inner.state().pending.remove(&self.id);
    }
}

/// Cheap handle to the shared link state.
#[derive(Debug, Clone)]
pub struct DaemonLinkAdapter {
    inner: Arc<Inner>,
}

impl DaemonLinkAdapter {
    /// A link with no stream attached.
    #[must_use]
    pub fn new(limits: LinkLimits) -> Self {
        Self {
            inner: Arc::new(Inner {
                limits,
                state: Mutex::new(State::default()),
                next_id: AtomicU64::new(FIRST_REQUEST_ID),
                ignored_replies: AtomicU64::new(0),
            }),
        }
    }

    /// Attach a new stream. A previous attachment is superseded and its
    /// waiters fail with [`LinkError::Closed`].
    #[must_use]
    pub(in crate::adapters) fn attach(&self) -> Attachment {
        let (tx, rx) = mpsc::channel(self.inner.limits.outbound_capacity.max(1));
        let mut state = self.inner.state();
        state.fail_all(&LinkError::Closed);
        state.generation = state.generation.wrapping_add(1);
        state.outbound = Some(tx);
        Attachment {
            generation: state.generation,
            outbound: rx,
        }
    }

    /// The stream with this generation ended. Later generations are left
    /// alone, so a slow teardown cannot detach its successor.
    pub fn detach(&self, generation: u64) {
        let mut state = self.inner.state();
        if state.generation == generation {
            state.outbound = None;
            state.fail_all(&LinkError::Closed);
        }
    }

    /// Detach whatever is attached (shutdown).
    pub fn detach_all(&self) {
        let mut state = self.inner.state();
        state.outbound = None;
        state.fail_all(&LinkError::Closed);
    }

    /// Route one daemon reply to its waiter. Replies with id 0 (the hello),
    /// unknown ids and repeats are counted and otherwise ignored.
    pub fn on_reply(&self, reply: &NotificationReply) {
        if reply.id == 0 {
            return;
        }
        let waiter = self.inner.state().pending.remove(&reply.id);
        match waiter {
            Some(waiter) => {
                // The caller may have timed out between lookup and send.
                let _ = waiter.send(reply_result(reply));
            }
            None => {
                self.inner.ignored_replies.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// Replies that matched no waiting request.
    #[must_use]
    pub fn ignored_replies(&self) -> u64 {
        self.inner.ignored_replies.load(Ordering::Relaxed)
    }

    /// True while a daemon stream is attached.
    #[must_use]
    pub fn is_online(&self) -> bool {
        self.inner.state().outbound.is_some()
    }

    /// Requests currently waiting for a reply.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn pending_len(&self) -> usize {
        self.inner.state().pending.len()
    }
}

impl DaemonLink for DaemonLinkAdapter {
    async fn send(&self, action: ConfigAction) -> Result<Reply, LinkError> {
        let inner = &*self.inner;
        let (id, tx, reply_rx) = {
            let mut state = inner.state();
            let tx = state.outbound.clone().ok_or(LinkError::Offline)?;
            if state.pending.len() >= inner.limits.max_pending {
                return Err(LinkError::Busy);
            }
            let id = inner.next_id.fetch_add(1, Ordering::Relaxed);
            let (reply_tx, reply_rx) = oneshot::channel();
            state.pending.insert(id, reply_tx);
            drop(state);
            (id, tx, reply_rx)
        };
        let _guard = PendingGuard { inner, id };

        tx.try_send(notification_for(id, &action))
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => LinkError::Busy,
                mpsc::error::TrySendError::Closed(_) => LinkError::Closed,
            })?;

        match tokio::time::timeout(inner.limits.request_timeout, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(LinkError::Closed),
            Err(_) => Err(LinkError::Timeout),
        }
    }
}
