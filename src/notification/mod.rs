use std::collections::HashMap;
use std::time::Duration;

use anyhow::{Context, Result};
use futures_util::StreamExt;
use tracing::{debug, warn};
use zbus::Connection;

use crate::dbus_interfaces::logind::{Login1ManagerProxy, Login1SessionProxy};
use crate::dbus_interfaces::notifications::NotificationsProxy;

/// Describes a user session that can receive desktop notifications.
#[derive(Debug, Clone)]
pub struct UserSession {
    pub uid: u32,
    pub user_name: String,
    pub session_type: String,
}

/// Find all active graphical login sessions via logind.
pub async fn find_active_sessions(system_conn: &Connection) -> Result<Vec<UserSession>> {
    let manager = Login1ManagerProxy::new(system_conn)
        .await
        .context("connect to logind")?;

    let sessions = manager.list_sessions().await.context("list_sessions")?;
    let mut result = Vec::new();

    for (session_id, uid, user_name, _seat_id, session_path) in sessions {
        let builder = Login1SessionProxy::builder(system_conn)
            .path(session_path.as_ref())
            .map_err(|e| anyhow::anyhow!("invalid session path: {}", e))?;
        let session_proxy: Login1SessionProxy<'_> = builder
            .build()
            .await
            .context("build Login1SessionProxy")?;

        let active: bool = session_proxy.active().await.unwrap_or(false);
        if !active {
            debug!(session_id, "session not active, skipping");
            continue;
        }

        let session_type: String = session_proxy.session_type().await.unwrap_or_default();
        if session_type != "x11" && session_type != "wayland" && session_type != "mir" {
            debug!(session_id, session_type, "session is not graphical, skipping");
            continue;
        }

        result.push(UserSession {
            uid,
            user_name,
            session_type,
        });
    }

    Ok(result)
}

/// Connect to the per-user session bus at `/run/user/{uid}/bus`.
pub async fn connect_session_bus(uid: u32) -> Result<Connection> {
    let address = format!("unix:path=/run/user/{}/bus", uid);
    zbus::ConnectionBuilder::address(address.as_str())
        .map_err(|e| anyhow::anyhow!("bad address: {}", e))?
        .build()
        .await
        .with_context(|| format!("connect to session bus for uid {}", uid))
}

// ── Public API ───────────────────────────────────────────────────────────────

/// Send a desktop notification to every active graphical user session.
///
/// Returns a vec of `(notification_id, session_connection)` — one entry per
/// session that successfully received the notification.  The caller can then
/// call [`monitor_action`] on each entry to wait for user interaction.
pub async fn send_to_all_users(
    system_conn: &Connection,
    summary: &str,
    body: &str,
    actions: &[(&str, &str)], // (key, label) pairs
    app_name: &str,
) -> Result<Vec<(u32, Connection)>> {
    let sessions = find_active_sessions(system_conn).await?;
    let mut results = Vec::new();

    // Flatten actions into the flat list expected by the spec:  [key, label, key, label, …]
    let action_vec: Vec<&str> = actions.iter().flat_map(|(k, l)| [*k, *l]).collect();

    for session in sessions {
        match connect_session_bus(session.uid).await {
            Err(e) => {
                warn!(uid = session.uid, "could not connect to session bus: {:#}", e);
                continue;
            }
            Ok(conn) => {
                match send_notification(&conn, app_name, summary, body, &action_vec, -1).await {
                    Err(e) => {
                        warn!(uid = session.uid, "could not send notification: {:#}", e);
                    }
                    Ok(id) => {
                        debug!(uid = session.uid, notification_id = id, "notification sent");
                        results.push((id, conn));
                    }
                }
            }
        }
    }

    Ok(results)
}

/// Send a single notification on the given connection and return the assigned id.
pub async fn send_notification(
    conn: &Connection,
    app_name: &str,
    summary: &str,
    body: &str,
    actions: &[&str],
    expire_timeout: i32,
) -> Result<u32> {
    let proxy = NotificationsProxy::new(conn)
        .await
        .context("build NotificationsProxy")?;

    let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();

    let id = proxy
        .notify(
            app_name,
            0,
            "phone",
            summary,
            body,
            actions.to_vec(),
            hints,
            expire_timeout,
        )
        .await
        .context("Notify call")?;

    Ok(id)
}

/// Close a previously sent notification.
pub async fn close_notification(conn: &Connection, notification_id: u32) -> Result<()> {
    let proxy = NotificationsProxy::new(conn)
        .await
        .context("build NotificationsProxy")?;
    proxy
        .close_notification(notification_id)
        .await
        .context("CloseNotification")?;
    Ok(())
}

/// Wait up to `timeout_secs` for the user to invoke an action on `notification_id`.
///
/// Returns `Some(action_key)` if an action was invoked, or `None` if the
/// notification was closed / timed out without an action.
pub async fn monitor_action(
    conn: &Connection,
    notification_id: u32,
    timeout_secs: u64,
) -> Result<Option<String>> {
    let proxy = NotificationsProxy::new(conn)
        .await
        .context("build NotificationsProxy for monitor")?;

    let mut action_stream = proxy
        .receive_action_invoked()
        .await
        .context("subscribe ActionInvoked")?;

    let mut closed_stream = proxy
        .receive_notification_closed()
        .await
        .context("subscribe NotificationClosed")?;

    let timeout = tokio::time::sleep(Duration::from_secs(timeout_secs));
    tokio::pin!(timeout);

    loop {
        tokio::select! {
            Some(signal) = action_stream.next() => {
                if let Ok(args) = signal.args() {
                    if args.notification_id == notification_id {
                        return Ok(Some(args.action_key.clone()));
                    }
                }
            }
            Some(signal) = closed_stream.next() => {
                if let Ok(args) = signal.args() {
                    if args.notification_id == notification_id {
                        return Ok(None);
                    }
                }
            }
            _ = &mut timeout => {
                return Ok(None);
            }
        }
    }
}
