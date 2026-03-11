use zbus::proxy;
use zbus::zvariant::OwnedObjectPath;

/// Session tuple returned by ListSessions:
/// (session_id, uid, user_name, seat_id, session_path)
pub type SessionInfo = (String, u32, String, String, OwnedObjectPath);

/// org.freedesktop.login1.Manager on the system bus at /org/freedesktop/login1.
#[proxy(
    interface = "org.freedesktop.login1.Manager",
    default_service = "org.freedesktop.login1",
    default_path = "/org/freedesktop/login1"
)]
pub trait Login1Manager {
    /// List all login sessions.
    fn list_sessions(&self) -> zbus::Result<Vec<SessionInfo>>;
}

/// org.freedesktop.login1.Session
///
/// The `Type` property is accessed via `session_type()` to avoid the `r#type`
/// identifier issue with the zbus property-change signal generator.
#[proxy(
    interface = "org.freedesktop.login1.Session",
    default_service = "org.freedesktop.login1"
)]
pub trait Login1Session {
    /// Session type: "x11", "wayland", "tty", "mir", "unspecified", …
    /// The DBUS property is named "Type"; we map it to `session_type` to avoid
    /// Rust reserved-word complications.
    #[zbus(name = "Type", property(emits_changed_signal = "false"))]
    fn session_type(&self) -> zbus::Result<String>;

    /// Whether this is the currently active session for the seat.
    #[zbus(property(emits_changed_signal = "false"))]
    fn active(&self) -> zbus::Result<bool>;

    /// X11 display string (empty for Wayland sessions).
    #[zbus(property(emits_changed_signal = "false"))]
    fn display(&self) -> zbus::Result<String>;
}
