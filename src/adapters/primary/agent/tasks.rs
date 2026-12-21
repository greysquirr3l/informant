//! Owned background tasks and periodic timers.
//!
//! Every spawned task carries its shutdown signal and `JoinHandle`; shutdown
//! waits up to a grace period, then aborts what did not stop.

use std::future::Future;
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

/// A task with its own shutdown signal, awaited or aborted on stop.
#[derive(Debug)]
pub(crate) struct OwnedTask {
    shutdown: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
}

impl OwnedTask {
    /// Wrap a task already spawned with the matching shutdown receiver.
    pub(crate) const fn new(shutdown: oneshot::Sender<()>, task: JoinHandle<()>) -> Self {
        Self {
            shutdown: Some(shutdown),
            task: Some(task),
        }
    }

    /// Ask the task to stop and wait up to `grace` for it, then abort it.
    pub(crate) async fn shutdown(mut self, grace: Duration) {
        if let Some(signal) = self.shutdown.take() {
            let _ = signal.send(());
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(grace, &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

impl Drop for OwnedTask {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

/// Spawn a task that calls `tick` every `period`, first after one period.
/// A slow tick delays the next one instead of piling up.
pub(crate) fn spawn_periodic<F, Fut>(period: Duration, mut tick: F) -> OwnedTask
where
    F: FnMut() -> Fut + Send + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let (shutdown, mut stop) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let period = period.max(Duration::from_millis(1));
        let mut timer = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                _ = timer.tick() => tick().await,
            }
        }
    });
    OwnedTask::new(shutdown, task)
}
