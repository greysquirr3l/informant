//! Driven adapter for `informant doctor`: asks the session bus and the systemd
//! user manager what the desktop provides.

use std::time::Duration;

use crate::application::doctor::{DesktopProbe, NotificationServer, TrayHost};

/// Longest wait for any one answer; a hung server must not hang the command.
const CALL_TIMEOUT: Duration = Duration::from_secs(2);

#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
trait ServerInfo {
    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;

    /// `(name, vendor, version, spec_version)`.
    fn get_server_information(&self) -> zbus::Result<(String, String, String, String)>;
}

#[zbus::proxy(
    interface = "org.kde.StatusNotifierWatcher",
    default_service = "org.kde.StatusNotifierWatcher",
    default_path = "/StatusNotifierWatcher"
)]
trait Watcher {
    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> zbus::Result<bool>;
}

/// Probes the live desktop session.
#[derive(Debug, Default, Clone, Copy)]
pub struct SessionProbe;

async fn bounded<T>(call: impl Future<Output = zbus::Result<T>>) -> Option<T> {
    tokio::time::timeout(CALL_TIMEOUT, call).await.ok()?.ok()
}

async fn notification_server() -> Option<NotificationServer> {
    let connection = bounded(zbus::Connection::session()).await?;
    let proxy = bounded(ServerInfoProxy::new(&connection)).await?;
    let (name, _vendor, version, spec_version) = bounded(proxy.get_server_information()).await?;
    let capabilities = bounded(proxy.get_capabilities()).await.unwrap_or_default();
    Some(NotificationServer {
        name,
        version,
        spec_version,
        capabilities,
    })
}

async fn tray_host() -> TrayHost {
    let Some(connection) = bounded(zbus::Connection::session()).await else {
        return TrayHost::NoWatcher;
    };
    let built = WatcherProxy::builder(&connection)
        .cache_properties(zbus::proxy::CacheProperties::No)
        .build();
    let Some(proxy) = bounded(built).await else {
        return TrayHost::NoWatcher;
    };
    match bounded(proxy.is_status_notifier_host_registered()).await {
        Some(true) => TrayHost::Present,
        Some(false) => TrayHost::NoHost,
        None => TrayHost::NoWatcher,
    }
}

fn environment_has_wayland(listing: &str) -> bool {
    listing.lines().any(|line| {
        line.strip_prefix("WAYLAND_DISPLAY=")
            .is_some_and(|v| !v.is_empty())
    })
}

async fn user_manager_has_wayland() -> Option<bool> {
    let output = tokio::process::Command::new("systemctl")
        .args(["--user", "show-environment"])
        .output();
    let output = tokio::time::timeout(CALL_TIMEOUT, output)
        .await
        .ok()?
        .ok()?;
    output
        .status
        .success()
        .then(|| environment_has_wayland(&String::from_utf8_lossy(&output.stdout)))
}

impl DesktopProbe for SessionProbe {
    fn notification_server(&self) -> impl Future<Output = Option<NotificationServer>> + Send {
        notification_server()
    }

    fn tray_host(&self) -> impl Future<Output = TrayHost> + Send {
        tray_host()
    }

    fn user_manager_has_wayland(&self) -> impl Future<Output = Option<bool>> + Send {
        user_manager_has_wayland()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_wayland_display_in_a_manager_listing() {
        assert!(environment_has_wayland(
            "A=1\nWAYLAND_DISPLAY=wayland-1\nB=2\n"
        ));
        assert!(!environment_has_wayland("A=1\nWAYLAND_DISPLAY=\n"));
        assert!(!environment_has_wayland("XWAYLAND_DISPLAY=x\n"));
    }
}
