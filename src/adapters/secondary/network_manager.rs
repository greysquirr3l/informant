//! `NetworkManager` D-Bus watcher: reports the id of `NetworkManager`'s primary
//! active connection, once on start and whenever it changes.
//!
//! The agent owns the watcher task and its bounded queue; a missing
//! `NetworkManager` is reported as [`NetworkError::Unavailable`] and the caller
//! logs it once and keeps running. No property read blocks forever: every
//! D-Bus await is bounded by [`DBUS_TIMEOUT`].

use std::time::Duration;

use thiserror::Error;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_stream::StreamExt;
use zbus::Connection;
use zbus::proxy::CacheProperties;
use zbus::zvariant::OwnedObjectPath;

use crate::application::profiles::parse_connection_id;

/// Queue depth from the watcher task to its consumer.
pub const WATCH_QUEUE: usize = 8;

/// Upper bound for one D-Bus property read or proxy build.
const DBUS_TIMEOUT: Duration = Duration::from_secs(3);

/// Why the `NetworkManager` watcher could not start.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NetworkError {
    /// `NetworkManager` is not on the bus, or did not answer in time.
    #[error("NetworkManager is not available: {0}")]
    Unavailable(String),
}

/// Primary connection property of the `NetworkManager` manager object.
#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager",
    default_service = "org.freedesktop.NetworkManager",
    default_path = "/org/freedesktop/NetworkManager"
)]
trait NetworkManager {
    /// Object path of the primary active connection, or `/` when offline.
    #[zbus(property)]
    fn primary_connection(&self) -> zbus::Result<OwnedObjectPath>;
}

/// `Id` property of one active connection object.
#[zbus::proxy(
    interface = "org.freedesktop.NetworkManager.Connection.Active",
    default_service = "org.freedesktop.NetworkManager"
)]
trait ActiveConnection {
    /// Connection identifier (for a Wi-Fi network, its SSID).
    #[zbus(property)]
    fn id(&self) -> zbus::Result<String>;
}

/// The active-connection path from a `PrimaryConnection` value, or `None`
/// for the root path `NetworkManager` uses when disconnected.
#[must_use]
pub fn primary_path(path: &str) -> Option<&str> {
    let trimmed = path.trim();
    if trimmed.is_empty() || trimmed == "/" {
        None
    } else {
        Some(trimmed)
    }
}

fn timeout_error(what: &str) -> NetworkError {
    NetworkError::Unavailable(format!("timed out {what}"))
}

/// Resolve an active connection path to its connection id, if it is still
/// present and valid.
async fn resolve_id(connection: &Connection, path: &str) -> Option<String> {
    let path = primary_path(path)?;
    let proxy = match tokio::time::timeout(
        DBUS_TIMEOUT,
        ActiveConnectionProxy::builder(connection)
            .path(path)
            .ok()?
            .cache_properties(CacheProperties::Yes)
            .build(),
    )
    .await
    {
        Ok(Ok(proxy)) => proxy,
        Ok(Err(error)) => {
            tracing::debug!(%error, "NetworkManager active connection proxy failed");
            return None;
        }
        Err(_) => {
            tracing::debug!("NetworkManager active connection proxy timed out");
            return None;
        }
    };
    let raw = match tokio::time::timeout(DBUS_TIMEOUT, proxy.id()).await {
        Ok(Ok(raw)) => raw,
        Ok(Err(error)) => {
            tracing::debug!(%error, "NetworkManager active connection id failed");
            return None;
        }
        Err(_) => {
            tracing::debug!("NetworkManager active connection id timed out");
            return None;
        }
    };
    parse_connection_id(&raw).ok()
}

/// A running `NetworkManager` watcher; aborts its task on shutdown or drop.
#[derive(Debug)]
pub struct NetworkManagerWatcher {
    task: Option<JoinHandle<()>>,
}

impl NetworkManagerWatcher {
    /// Connect to `NetworkManager` on `connection`, subscribe to
    /// `PrimaryConnection` changes and return the watcher plus a bounded
    /// receiver of connection ids (`None` when disconnected).
    ///
    /// # Errors
    /// [`NetworkError::Unavailable`] when `NetworkManager` is not on the bus or
    /// its initial property cannot be read in time.
    pub async fn start(
        connection: &Connection,
    ) -> Result<(Self, mpsc::Receiver<Option<String>>), NetworkError> {
        let proxy = tokio::time::timeout(
            DBUS_TIMEOUT,
            NetworkManagerProxy::builder(connection)
                .cache_properties(CacheProperties::Yes)
                .build(),
        )
        .await
        .map_err(|_| timeout_error("contacting NetworkManager"))?
        .map_err(|error| NetworkError::Unavailable(error.to_string()))?;
        let initial_path = tokio::time::timeout(DBUS_TIMEOUT, proxy.primary_connection())
            .await
            .map_err(|_| timeout_error("reading PrimaryConnection"))?
            .map_err(|error| NetworkError::Unavailable(error.to_string()))?;
        let mut changes = proxy.receive_primary_connection_changed().await;
        let (tx, rx) = mpsc::channel(WATCH_QUEUE);
        let connection = connection.clone();
        let task = tokio::spawn(async move {
            let initial = resolve_id(&connection, initial_path.as_str()).await;
            let mut last = initial.clone();
            if tx.send(initial).await.is_err() {
                return;
            }
            while let Some(changed) = changes.next().await {
                let path = match tokio::time::timeout(DBUS_TIMEOUT, changed.get()).await {
                    Ok(Ok(path)) => path,
                    Ok(Err(error)) => {
                        tracing::debug!(%error, "NetworkManager PrimaryConnection read failed");
                        continue;
                    }
                    Err(_) => {
                        tracing::debug!("NetworkManager PrimaryConnection change timed out");
                        continue;
                    }
                };
                let current = resolve_id(&connection, path.as_str()).await;
                if current != last {
                    last = current.clone();
                    if tx.send(current).await.is_err() {
                        break;
                    }
                }
            }
        });
        Ok((Self { task: Some(task) }, rx))
    }

    /// Stop the watcher task and wait for it to finish.
    pub async fn shutdown(mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }
}

impl Drop for NetworkManagerWatcher {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primary_path_maps_root_and_empty_to_no_connection() {
        assert_eq!(primary_path("/"), None);
        assert_eq!(primary_path(""), None);
        assert_eq!(primary_path("   "), None);
        assert_eq!(
            primary_path("/org/freedesktop/NetworkManager/ActiveConnection/3"),
            Some("/org/freedesktop/NetworkManager/ActiveConnection/3")
        );
        assert_eq!(
            primary_path(" /org/freedesktop/NetworkManager/ActiveConnection/7 "),
            Some("/org/freedesktop/NetworkManager/ActiveConnection/7")
        );
    }

    #[test]
    fn unavailable_error_names_network_manager() {
        let error = NetworkError::Unavailable("no bus".to_owned());
        assert!(error.to_string().contains("NetworkManager"));
    }
}
