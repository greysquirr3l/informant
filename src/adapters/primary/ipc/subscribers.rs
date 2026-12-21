//! Registry of windows receiving live events.
//!
//! Memory is bounded twice: at most `max` subscribers, each with a queue of
//! `queue` events. A subscriber whose queue is full is removed on the spot (its
//! connection then tells it to resync); nothing ever grows to wait for it.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use thiserror::Error;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::mpsc::{self, Receiver, Sender};

use crate::application::ipc::EventDto;

/// Windows that may follow events at once.
pub const MAX_SUBSCRIBERS: usize = 16;
/// Events buffered per subscriber before it is dropped.
pub const QUEUE_CAPACITY: usize = 64;

/// The registry is full.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("too many event subscribers")]
pub struct Full;

#[derive(Debug)]
struct Entry {
    id: u64,
    tx: Sender<Arc<EventDto>>,
    overflowed: Arc<AtomicBool>,
}

#[derive(Debug, Default)]
struct Inner {
    next_id: u64,
    entries: Vec<Entry>,
}

/// Fan-out of events to subscribed connections.
#[derive(Debug)]
pub struct Subscribers {
    inner: Mutex<Inner>,
    max: usize,
    queue: usize,
}

impl Subscribers {
    /// Registry with the default limits.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Self::with_limits(MAX_SUBSCRIBERS, QUEUE_CAPACITY)
    }

    /// Registry with explicit limits (tests use small ones). A queue of zero
    /// is raised to one, which the channel requires.
    #[must_use]
    pub fn with_limits(max: usize, queue: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner::default()),
            max,
            queue: queue.max(1),
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        // Nothing awaits or panics under the lock, so a poisoned guard still
        // holds consistent data.
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Number of live subscribers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.lock().entries.len()
    }

    /// True when nobody is subscribed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Add a subscriber.
    ///
    /// # Errors
    /// Returns [`Full`] when `max` subscribers are already registered.
    pub fn subscribe(self: &Arc<Self>) -> Result<Subscription, Full> {
        let mut inner = self.lock();
        if inner.entries.len() >= self.max {
            return Err(Full);
        }
        let id = inner.next_id;
        inner.next_id = inner.next_id.wrapping_add(1);
        let (tx, rx) = mpsc::channel(self.queue);
        let overflowed = Arc::new(AtomicBool::new(false));
        inner.entries.push(Entry {
            id,
            tx,
            overflowed: Arc::clone(&overflowed),
        });
        drop(inner);
        Ok(Subscription {
            id,
            rx,
            overflowed,
            registry: Arc::downgrade(self),
        })
    }

    /// Hand `event` to every subscriber without waiting. A subscriber with a
    /// full queue is marked overflowed and removed; a closed one is removed.
    pub fn publish(&self, event: EventDto) {
        let event = Arc::new(event);
        self.lock()
            .entries
            .retain(|entry| match entry.tx.try_send(Arc::clone(&event)) {
                Ok(()) => true,
                Err(TrySendError::Full(_)) => {
                    entry.overflowed.store(true, Ordering::Release);
                    false
                }
                Err(TrySendError::Closed(_)) => false,
            });
    }

    fn remove(&self, id: u64) {
        self.lock().entries.retain(|entry| entry.id != id);
    }
}

/// One connection's feed. Dropping it unregisters.
#[derive(Debug)]
pub struct Subscription {
    id: u64,
    rx: Receiver<Arc<EventDto>>,
    overflowed: Arc<AtomicBool>,
    registry: Weak<Subscribers>,
}

impl Subscription {
    /// Next event; `None` once the registry dropped this subscriber (queued
    /// events are delivered first) or shut down.
    pub async fn next(&mut self) -> Option<Arc<EventDto>> {
        self.rx.recv().await
    }

    /// True when the registry removed this subscriber because it fell behind.
    #[must_use]
    pub fn overflowed(&self) -> bool {
        self.overflowed.load(Ordering::Acquire)
    }
}

impl Drop for Subscription {
    fn drop(&mut self) {
        if let Some(registry) = self.registry.upgrade() {
            registry.remove(self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(n: i64) -> EventDto {
        EventDto {
            time_nanos: n,
            process: "/usr/bin/x".into(),
            destination: "example.org".into(),
            port: 443,
            protocol: "tcp".into(),
            verdict: "allow".into(),
            rule: None,
        }
    }

    #[tokio::test]
    async fn full_queue_drops_the_subscriber_and_flags_it() -> Result<(), Full> {
        let registry = Subscribers::with_limits(2, 2);
        let mut sub = registry.subscribe()?;
        for n in 0..3 {
            registry.publish(event(n));
        }
        assert!(registry.is_empty());
        assert!(sub.overflowed());
        assert_eq!(sub.next().await.map(|e| e.time_nanos), Some(0));
        assert_eq!(sub.next().await.map(|e| e.time_nanos), Some(1));
        assert!(sub.next().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn cap_is_enforced_and_drop_frees_a_slot() -> Result<(), Full> {
        let registry = Subscribers::with_limits(1, 4);
        let first = registry.subscribe()?;
        assert!(registry.subscribe().is_err());
        drop(first);
        assert!(registry.is_empty());
        let _second = registry.subscribe()?;
        Ok(())
    }
}
