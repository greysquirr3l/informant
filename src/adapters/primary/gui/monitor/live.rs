//! Live event subscription for the monitor: one owned reader thread, a
//! bounded drop-oldest queue, and a GPUI apply task.
//!
//! The window process never starts tokio. The reader is a plain `std` thread
//! running the blocking `AgentClient::subscribe` loop; the foreground task
//! (`cx.spawn`, owned by the feed and therefore by the window entity) drains
//! the queue on a 50 ms timer and hands batches to the window state, which
//! updates the `ConnectionsModel` entity and calls `cx.notify()`. Dropping the
//! model stops the reader; dropping the feed joins it.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use gpui::{Context, Task, WeakEntity};
use tracing::debug;

use crate::adapters::secondary::agent_client::{AgentClient, ClientError};
use crate::application::connections_model::ConnectionsModel;
use crate::application::ipc::{EventDto, Response};

/// Queue capacity; the oldest event is dropped when the queue is full.
pub(super) const EVENT_QUEUE_CAP: usize = 256;
/// How long one blocking read may wait for an event before re-checking stop.
const READER_POLL: Duration = Duration::from_millis(100);
/// Connect timeout for one reconnect attempt.
const READER_CONNECT: Duration = Duration::from_millis(500);
/// Pause between reconnect attempts, sliced so stop is seen promptly.
const READER_RETRY: Duration = Duration::from_millis(250);
const RETRY_SLICES: u32 = 5;
/// How often the foreground task drains the queue.
const APPLY_INTERVAL: Duration = Duration::from_millis(50);

/// One batch of state the apply task took from the queue.
#[derive(Debug, Default)]
pub(super) struct LiveBatch {
    /// Events received since the last batch.
    pub events: Vec<EventDto>,
    /// Total events dropped because the queue was full.
    pub dropped: u64,
    /// Whether the subscription is currently established.
    pub live: bool,
}

/// Reader lifecycle shared by the reader thread and the foreground task.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
enum Lifecycle {
    /// The reader is running.
    #[default]
    Running,
    /// Shutdown was requested; the reader is winding down.
    Stopped,
    /// The reader thread has exited.
    Done,
}

#[derive(Debug, Default)]
struct QueueState {
    events: VecDeque<EventDto>,
    dropped: u64,
    live: bool,
    lifecycle: Lifecycle,
    reported_dropped: u64,
    reported_live: bool,
}

/// State shared between the reader thread and the foreground task.
#[derive(Debug, Default)]
struct LiveShared {
    state: Mutex<QueueState>,
}

impl LiveShared {
    fn lock(&self) -> std::sync::MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, event: EventDto) {
        let mut state = self.lock();
        if state.events.len() >= EVENT_QUEUE_CAP {
            drop(state.events.pop_front());
            state.dropped = state.dropped.saturating_add(1);
        }
        state.events.push_back(event);
    }

    fn set_live(&self, live: bool) {
        self.lock().live = live;
    }

    fn stop(&self) {
        let mut state = self.lock();
        if state.lifecycle == Lifecycle::Running {
            state.lifecycle = Lifecycle::Stopped;
        }
    }

    fn is_stopped(&self) -> bool {
        matches!(self.lock().lifecycle, Lifecycle::Stopped | Lifecycle::Done)
    }

    fn set_done(&self) {
        self.lock().lifecycle = Lifecycle::Done;
    }

    #[cfg(test)]
    fn is_done(&self) -> bool {
        self.lock().lifecycle == Lifecycle::Done
    }

    /// Take the pending batch, or `None` when nothing changed since the last call.
    fn take_batch(&self) -> Option<LiveBatch> {
        let mut state = self.lock();
        let events: Vec<EventDto> = state.events.drain(..).collect();
        let dropped = state.dropped;
        let live = state.live;
        if events.is_empty() && dropped == state.reported_dropped && live == state.reported_live {
            return None;
        }
        state.reported_dropped = dropped;
        state.reported_live = live;
        drop(state);
        Some(LiveBatch {
            events,
            dropped,
            live,
        })
    }
}

/// What the window state must implement to receive batches.
pub(super) trait LiveSink: 'static + Sized {
    /// Apply one drained batch. Called on the foreground thread.
    fn apply_live(&mut self, batch: LiveBatch, cx: &mut Context<'_, Self>);
}

/// A running subscription: reader thread handle plus the apply task.
pub(super) struct LiveFeed {
    shared: Arc<LiveShared>,
    reader: Option<JoinHandle<()>>,
    task: Option<Task<()>>,
}

impl std::fmt::Debug for LiveFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveFeed").finish_non_exhaustive()
    }
}

impl LiveFeed {
    /// Subscribe to `socket` and start applying events to `model` through
    /// `H::apply_live`. The reader reconnects while the agent is unavailable.
    pub(super) fn start<H: LiveSink>(
        socket: PathBuf,
        model: WeakEntity<ConnectionsModel>,
        cx: &Context<'_, H>,
    ) -> Self {
        let shared = Arc::new(LiveShared::default());
        let reader = match std::thread::Builder::new()
            .name("informant-monitor-events".to_owned())
            .spawn({
                let shared = Arc::clone(&shared);
                move || reader_loop(&socket, &shared)
            }) {
            Ok(handle) => Some(handle),
            Err(error) => {
                debug!(%error, "could not start the monitor event reader");
                shared.stop();
                shared.set_done();
                None
            }
        };
        let task_shared = Arc::clone(&shared);
        let task = cx.spawn(async move |host: WeakEntity<H>, cx| {
            loop {
                cx.background_executor().timer(APPLY_INTERVAL).await;
                let alive = model.update(cx, |_, _| ()).is_ok();
                if !alive {
                    task_shared.stop();
                    break;
                }
                if let Some(batch) = task_shared.take_batch()
                    && host
                        .update(cx, |state, cx| state.apply_live(batch, cx))
                        .is_err()
                {
                    task_shared.stop();
                    break;
                }
            }
        });
        Self {
            shared,
            reader,
            task: Some(task),
        }
    }

    /// Whether the reader thread has exited. Test-only: production stops the
    /// reader by dropping the feed (or the model).
    #[cfg(test)]
    pub(super) fn is_reader_finished(&self) -> bool {
        self.shared.is_done()
    }
}

impl Drop for LiveFeed {
    fn drop(&mut self) {
        self.shared.stop();
        drop(self.task.take());
        if let Some(handle) = self.reader.take()
            && handle.join().is_err()
        {
            debug!("monitor event reader thread ended abnormally");
        }
    }
}

fn reader_loop(socket: &Path, shared: &LiveShared) {
    while !shared.is_stopped() {
        run_once(socket, shared);
        shared.set_live(false);
        for _ in 0..RETRY_SLICES {
            if shared.is_stopped() {
                break;
            }
            std::thread::sleep(READER_RETRY / RETRY_SLICES);
        }
    }
    shared.set_done();
}

fn run_once(socket: &Path, shared: &LiveShared) {
    let Ok(client) = AgentClient::connect_with_timeout(socket, READER_CONNECT) else {
        return;
    };
    let stream = match client.subscribe(Some(READER_POLL)) {
        Ok(stream) => stream,
        Err(error) => {
            debug!(%error, "monitor event subscription refused");
            return;
        }
    };
    shared.set_live(true);
    for item in stream {
        if shared.is_stopped() {
            return;
        }
        match item {
            Ok(Response::Event(dto)) => shared.push(dto),
            Ok(Response::Resync) => return,
            Ok(_) | Err(ClientError::TimedOut) => {}
            Err(error) => {
                debug!(%error, "monitor event stream ended");
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queue_drops_oldest_at_capacity() -> Result<(), Box<dyn std::error::Error>> {
        let shared = LiveShared::default();
        let dto = EventDto {
            time_nanos: 0,
            process: "/usr/bin/a".into(),
            destination: "1.1.1.1".into(),
            port: 443,
            protocol: "tcp".into(),
            verdict: "allow".into(),
            rule: None,
        };
        for i in 0..(EVENT_QUEUE_CAP + 5) {
            shared.push(EventDto {
                time_nanos: i64::try_from(i).unwrap_or(i64::MAX),
                ..dto.clone()
            });
        }
        let batch = shared.take_batch().ok_or("a batch")?;
        assert_eq!(batch.events.len(), EVENT_QUEUE_CAP);
        assert_eq!(batch.dropped, 5);
        assert_eq!(batch.events.first().map(|e| e.time_nanos), Some(5));
        assert!(shared.take_batch().is_none(), "nothing new");
        shared.set_live(true);
        assert!(shared.take_batch().is_some_and(|b| b.live));
        assert!(shared.take_batch().is_none());
        Ok(())
    }
}

#[cfg(test)]
mod reader_tests {
    use std::time::Duration;

    use gpui::{AppContext as _, Context, Entity, TestAppContext};

    use super::*;

    struct Host {
        model: Option<Entity<ConnectionsModel>>,
        feed: Option<LiveFeed>,
    }

    impl LiveSink for Host {
        fn apply_live(&mut self, _batch: LiveBatch, _cx: &mut Context<'_, Self>) {}
    }

    #[test]
    fn dropping_the_model_ends_the_reader_task() {
        let cx = TestAppContext::single();
        let host = cx.update(|cx| {
            cx.new(|cx| {
                let model = cx.new(|_| ConnectionsModel::new());
                let feed = LiveFeed::start(
                    PathBuf::from("/nonexistent/informant-t20-reader.sock"),
                    model.downgrade(),
                    cx,
                );
                Host {
                    model: Some(model),
                    feed: Some(feed),
                }
            })
        });
        cx.update(|cx| {
            host.update(cx, |host, _| {
                host.model = None;
            });
        });
        let mut finished = false;
        for _ in 0..100 {
            cx.executor().advance_clock(Duration::from_millis(50));
            cx.run_until_parked();
            finished = cx.update(|cx| {
                host.read(cx)
                    .feed
                    .as_ref()
                    .is_some_and(LiveFeed::is_reader_finished)
            });
            if finished {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            finished,
            "the reader thread did not end after the model dropped"
        );
    }
}
