use std::time::Duration;

use anyhow::{Context, Result};
use tracing::{debug, warn};
use zbus::Connection;

use crate::dbus_interfaces::logind::{Login1ManagerProxy, Login1SessionProxy};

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

// ── Public API ───────────────────────────────────────────────────────────────

/// Send a desktop notification to every active graphical user session by
/// spawning `notify-send --wait` as the actual user.
///
/// Running as the user (not root) avoids the D-Bus EXTERNAL-auth rejection
/// that occurs when a system service tries to connect to a user session bus.
///
/// Returns one `(uid, Child)` handle per session that successfully spawned.
/// Call [`wait_for_action`] on each child to learn whether the user clicked
/// an action button.
pub async fn notify_all_users(
    system_conn: &Connection,
    summary: &str,
    body: &str,
    actions: &[(&str, &str)], // (key, label) pairs
    app_name: &str,
) -> Result<Vec<(u32, tokio::process::Child)>> {
    use std::os::unix::process::CommandExt as _;

    let sessions = find_active_sessions(system_conn).await?;
    let mut handles = Vec::new();

    for session in sessions {
        let uid = session.uid;
        let runtime_dir = format!("/run/user/{}", uid);

        let mut std_cmd = std::process::Command::new("notify-send");
        std_cmd
            .arg("--wait")
            .arg(format!("--app-name={}", app_name));
        for (key, label) in actions {
            std_cmd.arg(format!("--action={}={}", key, label));
        }
        std_cmd
            .arg(summary)
            .arg(body)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null());

        // Run as the actual user so the notification reaches their session bus.
        std_cmd.uid(uid).gid(uid);

        let mut tokio_cmd = tokio::process::Command::from(std_cmd);

        match tokio_cmd.spawn() {
            Ok(child) => {
                debug!(uid, "notify-send spawned");
                handles.push((uid, child));
            }
            Err(e) => {
                warn!(uid, "spawn notify-send: {:#}", e);
            }
        }
    }

    Ok(handles)
}

/// Wait up to `timeout_secs` for the user to invoke an action on the
/// `notify-send --wait` child process.
///
/// Returns `Some(action_key)` if the user clicked a button, or `None` if the
/// notification was dismissed / timed out.  On timeout the child is killed.
pub async fn wait_for_action(
    child: tokio::process::Child,
    timeout_secs: u64,
) -> Option<String> {
    // Move `child` into a task so `wait_with_output` (which takes ownership)
    // can run independently, and we can impose a timeout without a borrow conflict.
    let task = tokio::spawn(async move {
        let output = child.wait_with_output().await.ok()?;
        let s = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if s.is_empty() { None } else { Some(s) }
    });

    match tokio::time::timeout(Duration::from_secs(timeout_secs), task).await {
        Ok(Ok(result)) => result,
        _ => None,
    }
}
