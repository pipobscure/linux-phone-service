use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use tracing::{debug, error, info, warn};
use zbus::object_server::InterfaceRef;
use zbus::Connection;

use crate::audio;
use crate::dbus_interfaces::modem_manager::{
    CallProxy, MessagingProxy, ModemProxy, ObjectManagerProxy, SmsProxy, VoiceProxy,
};
use crate::notification;
use crate::service::phone_service::PhoneService;
use crate::service::{ActiveCall, CallDirection, ModemInfo, SharedState};

// ── MM call-state constants ───────────────────────────────────────────────────
const MM_CALL_STATE_RINGING_IN: i32 = 3;
const MM_CALL_STATE_ACTIVE: i32 = 4;
const MM_CALL_STATE_TERMINATED: i32 = 7;

const MM_CALL_DIRECTION_INCOMING: i32 = 0;

// ── Public entry point ────────────────────────────────────────────────────────

pub struct ModemMonitor;

impl ModemMonitor {
    /// Spawn all background tasks that watch ModemManager.
    pub async fn start(
        conn: Arc<Connection>,
        state: Arc<SharedState>,
        service_ref: InterfaceRef<PhoneService>,
    ) {
        let conn_clone = conn.clone();
        let state_clone = state.clone();
        let sref_clone = service_ref.clone();
        tokio::spawn(async move {
            if let Err(e) =
                watch_modem_manager(conn_clone, state_clone, sref_clone).await
            {
                error!("modem-manager watcher exited: {:#}", e);
            }
        });
    }
}

// ── Bus-level watcher ─────────────────────────────────────────────────────────

async fn watch_modem_manager(
    conn: Arc<Connection>,
    state: Arc<SharedState>,
    service_ref: InterfaceRef<PhoneService>,
) -> Result<()> {
    // Try to enumerate modems immediately in case MM is already running.
    if let Err(e) = enumerate_modems(&conn, &state, &service_ref).await {
        warn!("initial modem enumeration failed (MM may not be running): {:#}", e);
    }

    // Subscribe to ObjectManager signals for dynamic additions / removals.
    let obj_mgr = ObjectManagerProxy::new(conn.as_ref())
        .await
        .context("ObjectManagerProxy")?;

    let mut added_stream = obj_mgr
        .receive_interfaces_added()
        .await
        .context("receive_interfaces_added")?;
    let mut removed_stream = obj_mgr
        .receive_interfaces_removed()
        .await
        .context("receive_interfaces_removed")?;

    // Also watch for MM itself appearing/disappearing via NameOwnerChanged.
    let dbus_proxy = zbus::fdo::DBusProxy::new(conn.as_ref())
        .await
        .context("DBusProxy")?;
    let mut name_changed = dbus_proxy
        .receive_name_owner_changed()
        .await
        .context("NameOwnerChanged signal")?;

    loop {
        tokio::select! {
            Some(signal) = added_stream.next() => {
                if let Ok(args) = signal.args() {
                    let path = args.object_path.to_string();
                    let interfaces = args.interfaces_and_properties;
                    if interfaces.contains_key("org.freedesktop.ModemManager1.Modem") {
                        info!(path, "new modem detected via InterfacesAdded");
                        let c = conn.clone();
                        let s = state.clone();
                        let sr = service_ref.clone();
                        tokio::spawn(async move {
                            if let Err(e) = on_modem_added(&c, &path, &s, &sr).await {
                                error!(path, "on_modem_added: {:#}", e);
                            }
                        });
                    }
                }
            }
            Some(signal) = removed_stream.next() => {
                if let Ok(args) = signal.args() {
                    let path = args.object_path.to_string();
                    if args.interfaces.iter().any(|i| i == "org.freedesktop.ModemManager1.Modem") {
                        info!(path, "modem removed via InterfacesRemoved");
                        state.known_modems.lock().await.remove(&path);
                        let ctxt = service_ref.signal_context();
                        if let Err(e) = PhoneService::modem_removed(ctxt, &path).await {
                            warn!(path, "emit ModemRemoved: {:#}", e);
                        }
                    }
                }
            }
            Some(signal) = name_changed.next() => {
                if let Ok(args) = signal.args() {
                    if args.name == "org.freedesktop.ModemManager1" {
                        if args.new_owner.as_deref().unwrap_or("").is_empty() {
                            info!("ModemManager disappeared from bus");
                            state.known_modems.lock().await.clear();
                        } else {
                            info!("ModemManager appeared on bus, enumerating modems");
                            let c = conn.clone();
                            let s = state.clone();
                            let sr = service_ref.clone();
                            tokio::spawn(async move {
                                if let Err(e) = enumerate_modems(&c, &s, &sr).await {
                                    error!("enumerate_modems after MM start: {:#}", e);
                                }
                            });
                        }
                    }
                }
            }
        }
    }
}

// ── Modem enumeration ─────────────────────────────────────────────────────────

async fn enumerate_modems(
    conn: &Connection,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
) -> Result<()> {
    let obj_mgr = ObjectManagerProxy::new(conn)
        .await
        .context("ObjectManagerProxy")?;

    let objects = obj_mgr
        .get_managed_objects()
        .await
        .context("GetManagedObjects")?;

    for (path, interfaces) in objects {
        if interfaces.contains_key("org.freedesktop.ModemManager1.Modem") {
            let path_str = path.to_string();
            info!(path = path_str, "found modem during enumeration");
            if let Err(e) = on_modem_added(conn, &path_str, state, service_ref).await {
                warn!(path = path_str, "on_modem_added during enum: {:#}", e);
            }
        }
    }

    Ok(())
}

// ── Per-modem handler ─────────────────────────────────────────────────────────

async fn on_modem_added(
    conn: &Connection,
    modem_path: &str,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
) -> Result<()> {
    let modem = ModemProxy::builder(conn)
        .path(modem_path)
        .map_err(|e| anyhow::anyhow!("modem path: {}", e))?
        .build()
        .await
        .context("build ModemProxy")?;

    let manufacturer = modem.manufacturer().await.unwrap_or_default();
    let model = modem.model().await.unwrap_or_default();
    let equipment_id = modem.equipment_identifier().await.unwrap_or_default();
    let modem_state = modem.state().await.unwrap_or(0);

    let info = ModemInfo {
        path: modem_path.to_string(),
        manufacturer,
        model,
        equipment_id,
        state: modem_state,
    };

    state
        .known_modems
        .lock()
        .await
        .insert(modem_path.to_string(), info);

    let ctxt = service_ref.signal_context();
    if let Err(e) = PhoneService::modem_added(ctxt, modem_path).await {
        warn!(modem_path, "emit ModemAdded: {:#}", e);
    }

    // Spawn the call + SMS monitors for this modem.
    let conn_clone = conn.clone();
    let state_clone = state.clone();
    let sref_clone = service_ref.clone();
    let mp = modem_path.to_string();
    tokio::spawn(async move {
        if let Err(e) = monitor_modem(conn_clone, &mp, state_clone, sref_clone).await {
            error!(modem_path = mp, "monitor_modem exited: {:#}", e);
        }
    });

    Ok(())
}

async fn monitor_modem(
    conn: Connection,
    modem_path: &str,
    state: Arc<SharedState>,
    service_ref: InterfaceRef<PhoneService>,
) -> Result<()> {
    info!(modem_path, "starting voice + SMS monitor");

    let voice = VoiceProxy::builder(&conn)
        .path(modem_path)
        .map_err(|e| anyhow::anyhow!("voice path: {}", e))?
        .build()
        .await
        .context("build VoiceProxy")?;

    let messaging = MessagingProxy::builder(&conn)
        .path(modem_path)
        .map_err(|e| anyhow::anyhow!("messaging path: {}", e))?
        .build()
        .await
        .context("build MessagingProxy")?;

    let mut call_added_stream = voice
        .receive_call_added()
        .await
        .context("subscribe CallAdded")?;

    let mut sms_added_stream = messaging
        .receive_added()
        .await
        .context("subscribe SMS Added")?;

    // Check for any already-ringing calls.
    match voice.list_calls().await {
        Ok(existing) => {
            for call_path in existing {
                let cp = call_path.to_string();
                if let Err(e) = handle_call_added(
                    &conn,
                    &cp,
                    &state,
                    &service_ref,
                    modem_path,
                )
                .await
                {
                    warn!(call_path = cp, "handle existing call: {:#}", e);
                }
            }
        }
        Err(e) => warn!(modem_path, "ListCalls failed: {:#}", e),
    }

    loop {
        tokio::select! {
            Some(signal) = call_added_stream.next() => {
                if let Ok(args) = signal.args() {
                    let call_path = args.path.to_string();
                    info!(call_path, "CallAdded signal");
                    let c = conn.clone();
                    let s = state.clone();
                    let sr = service_ref.clone();
                    let mp = modem_path.to_string();
                    tokio::spawn(async move {
                        if let Err(e) = handle_call_added(&c, &call_path, &s, &sr, &mp).await {
                            error!(call_path, "handle_call_added: {:#}", e);
                        }
                    });
                }
            }
            Some(signal) = sms_added_stream.next() => {
                if let Ok(args) = signal.args() {
                    if args.received {
                        let sms_path = args.path.to_string();
                        info!(sms_path, "incoming SMS");
                        let c = conn.clone();
                        let s = state.clone();
                        let sr = service_ref.clone();
                        let mp = modem_path.to_string();
                        tokio::spawn(async move {
                            if let Err(e) = handle_sms_added(&c, &sms_path, &s, &sr, &mp).await {
                                error!(sms_path, "handle_sms_added: {:#}", e);
                            }
                        });
                    }
                }
            }
        }
    }
}

// ── Call handling ─────────────────────────────────────────────────────────────

async fn handle_call_added(
    conn: &Connection,
    call_path: &str,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
    modem_path: &str,
) -> Result<()> {
    let call_proxy = CallProxy::builder(conn)
        .path(call_path)
        .map_err(|e| anyhow::anyhow!("call path: {}", e))?
        .build()
        .await
        .context("build CallProxy")?;

    let direction = call_proxy.direction().await.context("Call.Direction")?;
    let call_state = call_proxy.state().await.context("Call.State")?;
    let number = call_proxy
        .number()
        .await
        .unwrap_or_else(|_| "unknown".into());

    info!(
        call_path,
        number,
        direction,
        call_state,
        "handling call added"
    );

    if direction == MM_CALL_DIRECTION_INCOMING && call_state == MM_CALL_STATE_RINGING_IN {
        let now = Utc::now();
        let db_id = state
            .storage
            .add_call(&number, "incoming", "ongoing", &now)
            .context("add_call to DB")?;

        {
            let mut active = state.active_calls.lock().await;
            active.insert(
                call_path.to_string(),
                ActiveCall {
                    call_path: call_path.to_string(),
                    number: number.clone(),
                    direction: CallDirection::Incoming,
                    db_id,
                    audio_session: None,
                    started_at: now,
                },
            );
        }

        // Emit IncomingCall signal.
        let ctxt = service_ref.signal_context();
        if let Err(e) = PhoneService::incoming_call(ctxt, &number, call_path).await {
            warn!(call_path, "emit IncomingCall: {:#}", e);
        }

        // Send desktop notification.
        let notif_results = notification::send_to_all_users(
            &state.system_conn,
            &format!("Incoming call from {}", number),
            "Use Answer or Decline to respond.",
            &[("answer", "Answer"), ("decline", "Decline")],
            "Phone",
        )
        .await
        .unwrap_or_default();

        // Spawn a task per notification to handle the user response.
        for (notif_id, session_conn) in notif_results {
            let s = state.clone();
            let cp = call_path.to_string();
            let sys = state.system_conn.clone();
            tokio::spawn(async move {
                handle_notification_response(notif_id, session_conn, &cp, &s, &sys).await;
            });
        }
    }

    // Spawn a state-change monitor for this call regardless of initial state.
    let conn_clone = conn.clone();
    let state_clone = state.clone();
    let sr_clone = service_ref.clone();
    let cp = call_path.to_string();
    let num = number.clone();
    let mp = modem_path.to_string();
    tokio::spawn(async move {
        if let Err(e) =
            monitor_call_state(conn_clone, &cp, &num, state_clone, sr_clone, &mp).await
        {
            error!(call_path = cp, "monitor_call_state: {:#}", e);
        }
    });

    Ok(())
}

async fn monitor_call_state(
    conn: Connection,
    call_path: &str,
    number: &str,
    state: Arc<SharedState>,
    service_ref: InterfaceRef<PhoneService>,
    modem_path: &str,
) -> Result<()> {
    let call_proxy = CallProxy::builder(&conn)
        .path(call_path)
        .map_err(|e| anyhow::anyhow!("call path: {}", e))?
        .build()
        .await
        .context("build CallProxy for state monitor")?;

    let mut state_changed = call_proxy
        .receive_state_changed()
        .await
        .map_err(|e| anyhow::anyhow!("subscribe StateChanged: {}", e))?;

    while let Some(signal) = state_changed.next().await {
        let args = match signal.args() {
            Ok(a) => a,
            Err(e) => {
                warn!(call_path, "bad StateChanged signal: {:#}", e);
                continue;
            }
        };

        let old_state: i32 = *args.old_state();
        let new_state: i32 = *args.new_state();
        info!(call_path, old_state, new_state, "call state changed");

        let ctxt = service_ref.signal_context();
        if let Err(e) =
            PhoneService::call_state_changed(ctxt, call_path, old_state, new_state).await
        {
            warn!(call_path, "emit CallStateChanged: {:#}", e);
        }

        match new_state {
            MM_CALL_STATE_ACTIVE => {
                on_call_active(call_path, number, &state, modem_path).await;
            }
            MM_CALL_STATE_TERMINATED => {
                on_call_terminated(call_path, number, &state, &service_ref).await;
                break;
            }
            _ => {}
        }
    }

    Ok(())
}

async fn on_call_active(
    call_path: &str,
    number: &str,
    state: &Arc<SharedState>,
    modem_path: &str,
) {
    info!(call_path, number, "call became active, setting up audio");

    let uid = find_active_user_uid(&state.system_conn).await.unwrap_or(1000);

    match audio::connect_modem_audio(modem_path, uid).await {
        Ok(session) => {
            let mut active = state.active_calls.lock().await;
            if let Some(call) = active.get_mut(call_path) {
                call.audio_session = Some(session);
                if let Err(e) = state
                    .storage
                    .update_call_disposition(call.db_id, "answered", None, None)
                {
                    warn!(call_path, "update_call_disposition answered: {:#}", e);
                }
            }
        }
        Err(e) => {
            warn!(call_path, "audio setup failed (continuing): {:#}", e);
            let active = state.active_calls.lock().await;
            if let Some(call) = active.get(call_path) {
                if let Err(e) = state
                    .storage
                    .update_call_disposition(call.db_id, "answered", None, None)
                {
                    warn!(call_path, "update_call_disposition answered (no audio): {:#}", e);
                }
            }
        }
    }
}

async fn on_call_terminated(
    call_path: &str,
    number: &str,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
) {
    info!(call_path, number, "call terminated");

    let ended_at = Utc::now();

    let mut active = state.active_calls.lock().await;
    let call = active.remove(call_path);
    drop(active);

    let disposition;
    if let Some(mut call) = call {
        if let Some(session) = call.audio_session.take() {
            if let Err(e) = audio::disconnect_modem_audio(session).await {
                warn!(call_path, "disconnect_modem_audio: {:#}", e);
            }
        }

        let duration_secs = (ended_at - call.started_at).num_seconds();

        // Determine disposition: if it's still "ongoing", it was missed.
        let current_disp = state
            .storage
            .get_calls(Some(1))
            .ok()
            .and_then(|v| v.into_iter().find(|r| r.id == call.db_id))
            .map(|r| r.disposition)
            .unwrap_or_else(|| "ongoing".to_string());

        disposition = if current_disp == "ongoing" {
            "missed".to_string()
        } else {
            current_disp
        };

        if let Err(e) = state.storage.update_call_disposition(
            call.db_id,
            &disposition,
            Some(&ended_at),
            Some(duration_secs),
        ) {
            warn!(call_path, "update_call_disposition terminated: {:#}", e);
        }
    } else {
        disposition = "missed".to_string();
    }

    let ctxt = service_ref.signal_context();
    if let Err(e) = PhoneService::call_ended(ctxt, call_path, number, &disposition).await {
        warn!(call_path, "emit CallEnded: {:#}", e);
    }
}

// ── Notification response handler ─────────────────────────────────────────────

async fn handle_notification_response(
    notif_id: u32,
    session_conn: zbus::Connection,
    call_path: &str,
    state: &Arc<SharedState>,
    system_conn: &Connection,
) {
    match notification::monitor_action(&session_conn, notif_id, 60).await {
        Ok(Some(action)) => {
            info!(call_path, action, "user responded to incoming call notification");
            match action.as_str() {
                "answer" => {
                    match CallProxy::builder(system_conn)
                        .path(call_path)
                        .and_then(|b| Ok(b))
                        .ok()
                    {
                        Some(builder) => match builder.build().await {
                            Ok(proxy) => {
                                if let Err(e) = proxy.accept().await {
                                    warn!(call_path, "Accept call: {:#}", e);
                                }
                            }
                            Err(e) => warn!(call_path, "build CallProxy for accept: {:#}", e),
                        },
                        None => warn!(call_path, "could not create CallProxy builder for answer"),
                    }
                }
                "decline" => {
                    match CallProxy::builder(system_conn)
                        .path(call_path)
                        .and_then(|b| Ok(b))
                        .ok()
                    {
                        Some(builder) => match builder.build().await {
                            Ok(proxy) => {
                                if let Err(e) = proxy.hangup().await {
                                    warn!(call_path, "Hangup call on decline: {:#}", e);
                                }
                                // Mark as declined in DB.
                                let active = state.active_calls.lock().await;
                                if let Some(call) = active.get(call_path) {
                                    if let Err(e) = state.storage.update_call_disposition(
                                        call.db_id,
                                        "declined",
                                        None,
                                        None,
                                    ) {
                                        warn!(call_path, "mark declined: {:#}", e);
                                    }
                                }
                            }
                            Err(e) => warn!(call_path, "build CallProxy for decline: {:#}", e),
                        },
                        None => warn!(call_path, "could not create CallProxy builder for decline"),
                    }
                }
                other => warn!(call_path, action = other, "unknown notification action"),
            }
        }
        Ok(None) => {
            debug!(call_path, "notification timed out or was dismissed");
        }
        Err(e) => {
            warn!(call_path, "monitor_action error: {:#}", e);
        }
    }
}

// ── SMS handling ──────────────────────────────────────────────────────────────

async fn handle_sms_added(
    conn: &Connection,
    sms_path: &str,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
    modem_path: &str,
) -> Result<()> {
    let sms_proxy = SmsProxy::builder(conn)
        .path(sms_path)
        .map_err(|e| anyhow::anyhow!("sms path: {}", e))?
        .build()
        .await
        .context("build SmsProxy")?;

    let number = sms_proxy.number().await.unwrap_or_else(|_| "unknown".into());
    let text = sms_proxy.text().await.unwrap_or_default();

    info!(sms_path, number, "incoming SMS");

    let now = Utc::now();
    let db_id = state
        .storage
        .add_sms(&number, &text, "incoming", &now, Some(modem_path))
        .context("add_sms to DB")?;

    let ctxt = service_ref.signal_context();
    if let Err(e) = PhoneService::incoming_sms(ctxt, &number, &text, db_id).await {
        warn!(sms_path, "emit IncomingSms: {:#}", e);
    }

    let preview = if text.len() > 80 {
        format!("{}…", &text[..80])
    } else {
        text.clone()
    };

    if let Err(e) = notification::send_to_all_users(
        &state.system_conn,
        &format!("SMS from {}", number),
        &preview,
        &[],
        "Phone",
    )
    .await
    {
        warn!(sms_path, "send SMS notification: {:#}", e);
    }

    Ok(())
}

// ── Utility ───────────────────────────────────────────────────────────────────

async fn find_active_user_uid(system_conn: &Connection) -> Option<u32> {
    notification::find_active_sessions(system_conn)
        .await
        .ok()?
        .into_iter()
        .next()
        .map(|s| s.uid)
}
