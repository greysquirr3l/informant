//! `NetworkManager` D-Bus watcher on the system bus: reports the id of
//! `NetworkManager`'s primary active connection, once on start and whenever it
//! changes.
//!
//! The agent owns the watcher task and its bounded queue; a missing system bus
//! is reported as [`NetworkError::SystemBus`] and a missing `NetworkManager`
//! as [`NetworkError::Unavailable`]; the caller logs it once and keeps running.
//! No D-Bus call blocks forever: every await is bounded by a timeout.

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

/// Upper bound for opening the system bus connection.
const SYSTEM_BUS_TIMEOUT: Duration = Duration::from_secs(3);

/// Why the `NetworkManager` watcher could not start.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NetworkError {
    /// The system bus could not be reached in time.
    #[error("system bus unavailable: {0}")]
    SystemBus(String),
    /// `NetworkManager` is not on the bus, or did not answer in time.
    #[error("NetworkManager is not available: {0}")]
    Unavailable(String),
}

/// Open a connection to the D-Bus system bus, where `NetworkManager` lives.
///
/// # Errors
/// [`NetworkError::SystemBus`] when the system bus cannot be reached or does
/// not answer within [`SYSTEM_BUS_TIMEOUT`].
pub async fn connect_system_bus() -> Result<Connection, NetworkError> {
    bounded_connect(Connection::system(), SYSTEM_BUS_TIMEOUT).await
}

async fn bounded_connect<F, E>(connect: F, timeout: Duration) -> Result<Connection, NetworkError>
where
    F: Future<Output = Result<Connection, E>>,
    E: std::fmt::Display,
{
    match tokio::time::timeout(timeout, connect).await {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(error)) => Err(NetworkError::SystemBus(error.to_string())),
        Err(_) => Err(NetworkError::SystemBus(format!(
            "timed out after {}s",
            timeout.as_secs()
        ))),
    }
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
    /// Connect to `NetworkManager` on `connection`, which must be a
    /// connection to the D-Bus system bus (see [`connect_system_bus`]),
    /// subscribe to `PrimaryConnection` changes and return the watcher plus a
    /// bounded receiver of connection ids (`None` when disconnected).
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

    #[tokio::test]
    async fn system_bus_failure_and_timeout_degrade_to_unavailable() {
        let failed = bounded_connect(
            std::future::ready(Err::<Connection, String>("no system bus".to_owned())),
            DBUS_TIMEOUT,
        )
        .await;
        assert!(
            matches!(failed, Err(NetworkError::SystemBus(ref reason)) if reason.contains("no system bus")),
            "{failed:?}"
        );
        let timed = bounded_connect(
            std::future::pending::<Result<Connection, String>>(),
            Duration::from_millis(10),
        )
        .await;
        assert!(
            matches!(timed, Err(NetworkError::SystemBus(ref reason)) if reason.contains("timed out")),
            "{timed:?}"
        );
    }

    #[tokio::test]
    async fn system_bus_watcher_starts_when_the_bus_is_available() {
        // The host may have no system bus (CI): that degradation is covered
        // above, so skip the live check when the bus cannot be reached.
        let Ok(connection) = connect_system_bus().await else {
            return;
        };
        match NetworkManagerWatcher::start(&connection).await {
            Ok((watcher, mut rx)) => {
                let first = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
                assert!(
                    matches!(first, Ok(Some(_))),
                    "watcher must report its initial primary connection: {first:?}"
                );
                watcher.shutdown().await;
            }
            Err(NetworkError::Unavailable(reason)) => {
                assert!(!reason.is_empty(), "unavailable reason must be reported");
            }
            Err(NetworkError::SystemBus(reason)) => {
                assert!(!reason.is_empty(), "system bus reason must be reported");
            }
        }
    }
}
