//! Owned timer task that refreshes due blocklist subscriptions.
//!
//! Wakes every `tick` and asks the `DueRefresh` port to refresh whatever is
//! due at the current unix time; the port filters with `domain::blocklist::due`
//! and bounds each download with its own timeout. The agent runtime
//! (`adapters/primary/agent/runtime.rs`) builds one scheduler over the shared
//! `BlocklistController`, keeps the handle for the process lifetime and calls
//! `shutdown` on stop.

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::application::blocklist_commands::{DueRefresh, REFRESH_TIMEOUT};

/// Interval between scheduler ticks. The shortest cadence is hourly, so five
/// minutes bounds how late a due list starts refreshing.
pub const DEFAULT_TICK: Duration = Duration::from_secs(300);

/// Owns the scheduler task. Dropping the handle aborts it.
#[derive(Debug)]
pub struct BlocklistScheduler {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl BlocklistScheduler {
    /// Spawn the timer for `refresher` at the default cadence
    /// ([`DEFAULT_TICK`]).
    #[must_use]
    pub fn spawn<R: DueRefresh + Send + Sync + 'static>(refresher: Arc<R>) -> Self {
        Self::spawn_with_tick(refresher, DEFAULT_TICK)
    }

    /// Spawn the timer for `refresher` waking every `tick`. The first refresh
    /// happens one `tick` after spawn; a list that is already due is picked up
    /// then.
    #[must_use]
    pub fn spawn_with_tick<R: DueRefresh + Send + Sync + 'static>(
        refresher: Arc<R>,
        tick: Duration,
    ) -> Self {
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();
        let task = tokio::spawn(async move {
            let tick = tick.max(Duration::from_secs(1));
            let mut interval = tokio::time::interval(tick);
            interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
            // The first tick of an interval resolves immediately; skip it so
            // starting the agent does not stampede every list's network fetch.
            interval.tick().await;
            let budget = REFRESH_TIMEOUT.saturating_add(tick);
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    _ = interval.tick() => {
                        let refresh = refresher.refresh_due(now_secs());
                        let _ = tokio::time::timeout(budget, refresh).await;
                    }
                }
            }
        });
        Self {
            shutdown: Some(shutdown_tx),
            task: Some(task),
        }
    }

    /// Stop the timer and wait up to `grace` for the task to finish before
    /// aborting it.
    pub async fn shutdown(mut self, grace: Duration) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
    }

    /// True once the task has finished.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }
}

impl Drop for BlocklistScheduler {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| {
            i64::try_from(elapsed.as_secs()).unwrap_or(i64::MAX)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::blocklist_commands::DueRefresh;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Default)]
    struct Counting(AtomicUsize);

    impl DueRefresh for Counting {
        fn refresh_due(
            &self,
            _now: i64,
        ) -> impl std::future::Future<
            Output = Vec<crate::application::blocklist_commands::DueRefreshResult>,
        > + Send {
            self.0.fetch_add(1, Ordering::SeqCst);
            std::future::ready(Vec::new())
        }
    }

    #[tokio::test(start_paused = true)]
    async fn ticks_when_due_and_stops_on_shutdown() {
        let counting = Arc::new(Counting::default());
        assert_eq!(DEFAULT_TICK, Duration::from_secs(300));
        let scheduler =
            BlocklistScheduler::spawn_with_tick(Arc::clone(&counting), Duration::from_secs(1));
        for _ in 0..5 {
            tokio::time::advance(Duration::from_millis(600)).await;
            tokio::task::yield_now().await;
        }
        let ticks = counting.0.load(Ordering::SeqCst);
        assert!(ticks >= 1, "expected at least one tick, got {ticks}");
        scheduler.shutdown(Duration::from_secs(1)).await;
        tokio::time::advance(Duration::from_secs(10)).await;
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        assert_eq!(counting.0.load(Ordering::SeqCst), ticks);
    }
}
