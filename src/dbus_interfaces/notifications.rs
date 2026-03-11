use std::collections::HashMap;

use zbus::proxy;
use zbus::zvariant::Value;

/// org.freedesktop.Notifications
///
/// This proxy is intentionally left without `default_service` / `default_path`
/// so that it can be constructed against a per-user session bus connection.
#[proxy(
    interface = "org.freedesktop.Notifications",
    default_service = "org.freedesktop.Notifications",
    default_path = "/org/freedesktop/Notifications"
)]
pub trait Notifications {
    /// Send a desktop notification.
    ///
    /// Returns the notification id assigned by the notification daemon.
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<&str>,
        hints: HashMap<&str, Value<'_>>,
        expire_timeout: i32,
    ) -> zbus::Result<u32>;

    /// Close a notification before it expires.
    fn close_notification(&self, id: u32) -> zbus::Result<()>;

    /// Emitted when the user invokes a notification action.
    #[zbus(signal)]
    fn action_invoked(&self, notification_id: u32, action_key: String) -> zbus::Result<()>;

    /// Emitted when a notification is closed.
    /// Reason: 1=expired 2=dismissed-by-user 3=closed-by-call 4=undefined
    #[zbus(signal)]
    fn notification_closed(&self, notification_id: u32, reason: u32) -> zbus::Result<()>;
}
