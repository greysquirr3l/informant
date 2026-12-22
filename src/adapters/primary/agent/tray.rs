//! Tray task: owns the `StatusNotifierItem`, refreshes it about once a minute
//! and after state changes, and shuts it down with the rest of the agent.

use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior};
use tracing::warn;

use crate::adapters::primary::tray::TrayService;
use crate::application::ask_rule::Clock;
use crate::application::prompt_notify::Notifier;
use crate::application::tray_menu::{Counts, DaemonState, TrayState};

use super::core::{AgentCore, AgentLauncher};
use super::state::lock;
use super::tasks::OwnedTask;

/// How often the tray is refreshed while running (keeps "N min left" fresh).
pub(crate) const TRAY_REFRESH: Duration = Duration::from_secs(60);

/// Current tray state from the shared agent state.
pub(crate) async fn build_tray_state<N, W>(core: &AgentCore<N, W>) -> TrayState
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    let stats = lock(&core.inner.stats).clone();
    let paused_until = core.inner.mode.pause_handler().pending().ok().flatten();
    let profile_summary = core.inner.profiles.summary().await;
    TrayState {
        mode: core.inner.cell.get(),
        paused_until,
        daemon: if core.inner.link.is_online() {
            DaemonState::Online
        } else {
            DaemonState::Offline
        },
        pending: u32::try_from(core.inner.flow.pending_count()).unwrap_or(u32::MAX),
        counts: Counts {
            connections: stats.connections,
            allowed: stats.accepted,
            denied: stats.dropped,
        },
        recently_denied: core.inner.recent.snapshot(),
        profiles: profile_summary.names,
        active_profile: profile_summary.active,
    }
}

/// Spawn the tray task. The tray starts before any host exists and registers
/// when one appears; a start error is logged and leaves the agent running
/// without a tray.
pub(crate) fn spawn_tray_task<N, W>(
    core: AgentCore<N, W>,
    refresh_rx: mpsc::Receiver<()>,
) -> OwnedTask
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    let (shutdown, mut stop) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        let core = Arc::new(core);
        let mut tray = match TrayService::spawn_or_skip(
            Arc::clone(&core),
            build_tray_state(&core).await,
            core.inner.clock.now_secs(),
        )
        .await
        {
            Ok(service) => service,
            Err(error) => {
                warn!(%error, "tray unavailable; continuing without a tray");
                None
            }
        };
        let mut refresh_rx = refresh_rx;
        let mut timer = tokio::time::interval_at(Instant::now() + TRAY_REFRESH, TRAY_REFRESH);
        timer.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = &mut stop => break,
                Some(()) = refresh_rx.recv() => {
                    if let Some(service) = tray.as_ref() {
                        service
                            .update(
                                build_tray_state(&core).await,
                                core.inner.clock.now_secs(),
                            )
                            .await;
                    }
                }
                _ = timer.tick() => {
                    if let Some(service) = tray.as_ref() {
                        service
                            .update(
                                build_tray_state(&core).await,
                                core.inner.clock.now_secs(),
                            )
                            .await;
                    }
                }
            }
        }
        if let Some(service) = tray.take() {
            service.shutdown().await;
        }
    });
    OwnedTask::new(shutdown, task)
}
