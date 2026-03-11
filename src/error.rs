// Error handling is done via anyhow throughout this codebase.

/// Convert an anyhow error into a zbus fdo error for DBUS interface methods.
pub fn to_fdo_error(e: anyhow::Error) -> zbus::fdo::Error {
    zbus::fdo::Error::Failed(format!("{:#}", e))
}
