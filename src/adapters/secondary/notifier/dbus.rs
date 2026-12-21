//! zbus client for `org.freedesktop.Notifications`.

use std::collections::HashMap;

use zbus::zvariant::Value;

/// Client proxy for the notification server.
#[zbus::proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
pub(super) trait Notifications {
    /// `Notify`; returns the notification id.
    #[expect(clippy::too_many_arguments, reason = "mirrors the D-Bus signature")]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    /// `CloseNotification`.
    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    /// `GetCapabilities`.
    fn get_capabilities(&self) -> zbus::Result<Vec<String>>;
}
