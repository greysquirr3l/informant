//! Desktop notification sender: [`Notifier`] over the session bus.
//!
//! The bus connection is made on first use, so building a [`DbusNotifier`]
//! never touches D-Bus. Unit tests use fakes at the [`Notifier`] seam; the only
//! real-bus test is `#[ignore]`d.

mod dbus;
mod hints;

use std::time::Duration;

use tokio::sync::OnceCell;
use zbus::Connection;

use crate::application::prompt_notify::{NotificationId, NotificationSpec, Notifier, NotifyError};
use dbus::NotificationsProxy;

const APP_NAME: &str = "Informant";
const APP_ICON: &str = "io.github.greysquirr3l.informant";
const CALL_TIMEOUT: Duration = Duration::from_secs(5);

/// Notifier backed by the session bus.
#[derive(Debug, Default)]
pub struct DbusNotifier {
    connection: OnceCell<Connection>,
    actions: OnceCell<bool>,
}

fn unavailable(e: &zbus::Error) -> NotifyError {
    NotifyError::Unavailable(e.to_string())
}

impl DbusNotifier {
    /// A notifier that connects on first use.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The session connection, opened lazily. The signal listener shares it.
    ///
    /// # Errors
    /// When no session bus is reachable.
    pub async fn connection(&self) -> Result<&Connection, NotifyError> {
        self.connection
            .get_or_try_init(|| async {
                tokio::time::timeout(CALL_TIMEOUT, Connection::session())
                    .await
                    .map_err(|_| NotifyError::Timeout)?
                    .map_err(|e| unavailable(&e))
            })
            .await
    }

    async fn proxy(&self) -> Result<NotificationsProxy<'_>, NotifyError> {
        NotificationsProxy::new(self.connection().await?)
            .await
            .map_err(|e| unavailable(&e))
    }
}

async fn bounded<T>(call: impl Future<Output = zbus::Result<T>>) -> Result<T, NotifyError> {
    tokio::time::timeout(CALL_TIMEOUT, call)
        .await
        .map_err(|_| NotifyError::Timeout)?
        .map_err(|e| unavailable(&e))
}

impl Notifier for DbusNotifier {
    async fn show(
        &self,
        spec: NotificationSpec,
        replaces: Option<NotificationId>,
    ) -> Result<NotificationId, NotifyError> {
        let proxy = self.proxy().await?;
        let actions: Vec<&str> = spec
            .actions
            .iter()
            .flat_map(|(key, label)| [key.as_str(), label.as_str()])
            .collect();
        let id = bounded(proxy.notify(
            APP_NAME,
            replaces.map_or(0, |n| n.0),
            APP_ICON,
            &spec.summary,
            &spec.body,
            &actions,
            hints::build(&spec),
            spec.expire_ms,
        ))
        .await?;
        Ok(NotificationId(id))
    }

    async fn close(&self, id: NotificationId) -> Result<(), NotifyError> {
        let proxy = self.proxy().await?;
        bounded(proxy.close_notification(id.0)).await
    }

    async fn supports_actions(&self) -> bool {
        // Only a successful answer is cached; a missing server is retried.
        let probe = async {
            let proxy = self.proxy().await?;
            let caps = bounded(proxy.get_capabilities()).await?;
            Ok::<bool, NotifyError>(caps.iter().any(|c| c == "actions"))
        };
        self.actions
            .get_or_try_init(|| probe)
            .await
            .copied()
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn construction_does_not_need_a_bus() {
        let n = DbusNotifier::new();
        assert!(n.connection.get().is_none());
    }

    /// Needs a session bus and a running notification server, so it is skipped
    /// in CI. Run with `cargo test notification -- --ignored`.
    #[tokio::test]
    #[ignore = "needs a session bus and a notification daemon"]
    async fn real_bus_reports_capabilities() {
        let n = DbusNotifier::new();
        let _ = n.supports_actions().await;
    }
}
