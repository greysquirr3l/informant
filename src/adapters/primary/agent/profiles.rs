//! Agent-side wiring for profiles: the daemon rule link used by profile
//! switches and the owned `NetworkManager` auto-switch task.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{Mutex as AsyncMutex, oneshot};
use tracing::{debug, info, warn};

use crate::adapters::secondary::daemon_link::DaemonLinkAdapter;
use crate::adapters::secondary::network_manager::NetworkManagerWatcher;
use crate::application::daemon_link::{ConfigAction, DaemonLink as _, LinkError};
use crate::application::profiles::ProfileRuleLink;
use crate::application::prompt_notify::Notifier;
use crate::domain::rule::Rule;

use super::core::{AgentCore, AgentLauncher};
use super::state::lock;
use super::tasks::OwnedTask;

/// Upper bound for one automatic profile switch, including daemon replies.
const AUTO_SWITCH_TIMEOUT: Duration = Duration::from_secs(10);

/// The daemon side of profile switching: the cached rules and the serialised
/// enable/disable send.
#[derive(Debug, Clone)]
pub(crate) struct AgentRuleLink {
    link: DaemonLinkAdapter,
    rules: Arc<Mutex<Vec<Rule>>>,
    rules_lock: Arc<AsyncMutex<()>>,
}

impl AgentRuleLink {
    /// Build the link over the shared rule cache and its edit lock.
    pub(crate) const fn new(
        link: DaemonLinkAdapter,
        rules: Arc<Mutex<Vec<Rule>>>,
        rules_lock: Arc<AsyncMutex<()>>,
    ) -> Self {
        Self {
            link,
            rules,
            rules_lock,
        }
    }
}

impl ProfileRuleLink for AgentRuleLink {
    fn loaded(&self) -> Vec<Rule> {
        lock(&self.rules).clone()
    }

    fn online(&self) -> bool {
        self.link.is_online()
    }

    async fn set_enabled(&self, rule: Rule, enable: bool) -> Result<(), LinkError> {
        let _guard = self.rules_lock.lock().await;
        let action = if enable {
            ConfigAction::EnableRule(rule.clone())
        } else {
            ConfigAction::DisableRule(rule.clone())
        };
        self.link.send(action).await?;
        let mut rules = lock(&self.rules);
        if let Some(slot) = rules.iter_mut().find(|cached| cached.name == rule.name) {
            slot.enabled = enable;
        }
        drop(rules);
        Ok(())
    }
}

/// Owns the `NetworkManager` watcher task and the task that applies bound
/// profiles. Both are stopped together on shutdown.
#[derive(Debug)]
pub(crate) struct NetworkAutoSwitch {
    watcher: NetworkManagerWatcher,
    consumer: OwnedTask,
}

impl NetworkAutoSwitch {
    /// Stop the watcher and its consumer, waiting up to `grace` for the
    /// consumer.
    pub(crate) async fn shutdown(self, grace: Duration) {
        self.watcher.shutdown().await;
        self.consumer.shutdown(grace).await;
    }
}

/// Start watching `NetworkManager` when the session bus connection is available.
///
/// A missing session bus or `NetworkManager` is logged once and returns `None`;
/// the agent keeps running without auto-switch.
pub(crate) async fn spawn_network_auto_switch<N, W>(
    core: AgentCore<N, W>,
    connection: Option<zbus::Connection>,
) -> Option<NetworkAutoSwitch>
where
    N: Notifier + Send + Sync + 'static,
    W: AgentLauncher + Send + Sync + 'static,
{
    let Some(connection) = connection else {
        debug!("session bus unavailable; profile auto-switch by network is off");
        return None;
    };
    let (watcher, mut rx) = match NetworkManagerWatcher::start(&connection).await {
        Ok(pair) => pair,
        Err(error) => {
            warn!(%error, "NetworkManager unavailable; profile auto-switch by network is off");
            return None;
        }
    };
    let (shutdown, mut stop) = oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                _ = &mut stop => break,
                message = rx.recv() => match message {
                    Some(connection_id) => {
                        match tokio::time::timeout(
                            AUTO_SWITCH_TIMEOUT,
                            core.inner.profiles.network_changed(connection_id),
                        )
                        .await
                        {
                            Ok(Ok(Some(name))) => {
                                info!(profile = %name, "switched profile for a network change");
                            }
                            Ok(Ok(None)) => {}
                            Ok(Err(error)) => {
                                warn!(%error, "auto-switch could not apply a profile");
                            }
                            Err(_) => warn!("auto-switch timed out"),
                        }
                        core.refresh_tray();
                    }
                    None => break,
                }
            }
        }
    });
    Some(NetworkAutoSwitch {
        watcher,
        consumer: OwnedTask::new(shutdown, task),
    })
}
