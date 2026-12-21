//! SQLite history owned by one task: bounded event ingress, the 250 ms flush
//! timer, the periodic prune and a final flush/checkpoint on shutdown.
//!
//! What removes an entry from the ingress queue: the flush timer drains it
//! every 250 ms; when it is full the oldest event is dropped and counted.
//! Every SQLite call runs inside `spawn_blocking`, never on an async thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::{Instant, MissedTickBehavior};
use tracing::{debug, warn};

use crate::adapters::secondary::sqlite::{DEFAULT_MAX_AGE_NANOS, DEFAULT_MAX_ROWS, SqliteStore};
use crate::application::prompt_flow::NanoClock;
use crate::application::record_event::{EventSink, NewEvent, StoreError};
use crate::application::settings::Settings;

use super::clock::SystemClock;

/// Events buffered between the daemon's pings and the SQLite writer.
pub(crate) const EVENT_QUEUE_CAPACITY: usize = 2048;
/// The history flush cadence the store contract asks the agent to drive.
pub(crate) const FLUSH_INTERVAL: Duration = Duration::from_millis(250);
/// Retention pruning runs hourly; the caps themselves are the store's.
pub(crate) const PRUNE_INTERVAL: Duration = Duration::from_secs(3600);

fn lock_store(store: &Mutex<SqliteStore>) -> MutexGuard<'_, SqliteStore> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

/// History retention caps; replaced live when the settings change. Defaults
/// match the store constants so behaviour is unchanged until a setting moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RetentionPolicy {
    /// Maximum rows kept.
    pub(crate) max_rows: u64,
    /// Maximum row age in nanoseconds.
    pub(crate) max_age_nanos: i64,
}

impl RetentionPolicy {
    /// The caps named by the stored settings.
    pub(crate) fn from_settings(settings: &Settings) -> Self {
        Self {
            max_rows: settings.history_max_rows,
            max_age_nanos: settings.history_max_age_nanos(),
        }
    }
}

impl Default for RetentionPolicy {
    fn default() -> Self {
        Self {
            max_rows: DEFAULT_MAX_ROWS,
            max_age_nanos: DEFAULT_MAX_AGE_NANOS,
        }
    }
}

/// Bounded ingress of events waiting for the writer. Full means drop-oldest.
#[derive(Debug)]
pub(crate) struct EventIngress {
    queue: Mutex<VecDeque<NewEvent>>,
    dropped: AtomicU64,
}

impl EventIngress {
    /// An empty ingress queue.
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
            dropped: AtomicU64::new(0),
        })
    }

    /// Queue one event. A full queue drops its oldest entry to make room.
    pub(crate) fn push(&self, event: NewEvent) {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if queue.len() >= EVENT_QUEUE_CAPACITY {
            queue.pop_front();
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
        queue.push_back(event);
    }

    fn take_all(&self) -> Vec<NewEvent> {
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }

    /// Events dropped because the queue was full.
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

/// Owns the writer task. Dropping the handle aborts it; shutdown drains it.
#[derive(Debug)]
pub(crate) struct HistoryWriter {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    ingress: Arc<EventIngress>,
}

async fn flush_batch(store: &Arc<Mutex<SqliteStore>>, ingress: &EventIngress) {
    let batch = ingress.take_all();
    if batch.is_empty() {
        return;
    }
    let store = Arc::clone(store);
    let joined = tokio::task::spawn_blocking(move || {
        let mut guard = lock_store(&store);
        for event in batch {
            if let Err(error) = guard.record(event) {
                return Some(error);
            }
        }
        guard.flush().err()
    })
    .await;
    match joined {
        Ok(None) => {}
        Ok(Some(error)) => warn!(%error, "history flush failed"),
        Err(error) => warn!(%error, "history writer task did not finish"),
    }
}

async fn prune(
    store: &Arc<Mutex<SqliteStore>>,
    retention: &Arc<Mutex<RetentionPolicy>>,
    now_nanos: i64,
) {
    let policy = *retention.lock().unwrap_or_else(PoisonError::into_inner);
    let store = Arc::clone(store);
    let joined = tokio::task::spawn_blocking(move || {
        let mut guard = lock_store(&store);
        let stats = guard.prune(policy.max_rows, policy.max_age_nanos, now_nanos)?;
        guard.wal_checkpoint_truncate()?;
        drop(guard);
        Ok::<_, StoreError>(stats)
    })
    .await;
    match joined {
        Ok(Ok(stats)) => debug!(?stats, "history pruned"),
        Ok(Err(error)) => warn!(%error, "history prune failed"),
        Err(error) => warn!(%error, "history prune task did not finish"),
    }
}

async fn checkpoint(store: &Arc<Mutex<SqliteStore>>) {
    let store = Arc::clone(store);
    let joined = tokio::task::spawn_blocking(move || {
        let guard = lock_store(&store);
        guard.wal_checkpoint_truncate()
    })
    .await;
    match joined {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(%error, "history checkpoint failed"),
        Err(error) => warn!(%error, "history checkpoint task did not finish"),
    }
}

impl HistoryWriter {
    /// Start the writer task for `store`. Must run inside a tokio runtime.
    pub(crate) fn spawn(
        store: SqliteStore,
        ingress: Arc<EventIngress>,
        clock: SystemClock,
        retention: Arc<Mutex<RetentionPolicy>>,
    ) -> Self {
        let store = Arc::new(Mutex::new(store));
        let task_ingress = Arc::clone(&ingress);
        let (shutdown, mut stop) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let mut flush_at =
                tokio::time::interval_at(Instant::now() + FLUSH_INTERVAL, FLUSH_INTERVAL);
            flush_at.set_missed_tick_behavior(MissedTickBehavior::Delay);
            let mut prune_at =
                tokio::time::interval_at(Instant::now() + PRUNE_INTERVAL, PRUNE_INTERVAL);
            prune_at.set_missed_tick_behavior(MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    _ = &mut stop => break,
                    _ = flush_at.tick() => flush_batch(&store, &task_ingress).await,
                    _ = prune_at.tick() => {
                        prune(&store, &retention, clock.now_nanos()).await;
                    }
                }
            }
            flush_batch(&store, &task_ingress).await;
            checkpoint(&store).await;
        });
        Self {
            shutdown: Some(shutdown),
            task: Some(task),
            ingress,
        }
    }

    /// Stop the writer, waiting up to `grace` for the final flush. A dropped
    /// event count is logged so a backed-up store is visible.
    pub(crate) async fn shutdown(mut self, grace: Duration) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
        let dropped = self.ingress.dropped();
        if dropped > 0 {
            warn!(dropped, "history events were dropped while the agent ran");
        }
    }
}

impl Drop for HistoryWriter {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}
