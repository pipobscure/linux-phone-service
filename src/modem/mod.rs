use std::os::unix::process::CommandExt as _;
use std::sync::Arc;

use anyhow::{Context, Result};
use chrono::Utc;
use futures_util::StreamExt;
use tracing::{debug, error, info, warn};
use zbus::object_server::InterfaceRef;
use zbus::Connection;

use crate::audio;
use std::sync::atomic::Ordering;

use crate::dbus_interfaces::modem_manager::{
    CallProxy, MessagingProxy, ModemProxy, ObjectManagerProxy, SmsProxy, VoiceProxy,
};
use crate::notification;
use crate::service::phone_service::PhoneService;
use crate::service::{ActiveCall, CallDirection, SharedState};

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
                        state.monitored_modems.lock().await.remove(&path);
                        let no_modems = {
                            let mut caps = state.modem_caps.lock().await;
                            caps.remove(&path);
                            let best = best_modem_path(&caps);
                            let best_score = best.as_deref()
                                .and_then(|p| caps.get(p).copied())
                                .unwrap_or(0);
                            *state.preferred_modem_path.lock().await = best;
                            state.voice_available.store(best_score >= 2, Ordering::Relaxed);
                            state.sms_available.store(best_score >= 1, Ordering::Relaxed);
                            caps.is_empty()
                        };
                        if no_modems {
                            let ctxt = service_ref.signal_context();
                            if let Err(e) = PhoneService::availability_changed(ctxt, false).await {
                                warn!(path, "emit AvailabilityChanged(false): {:#}", e);
                            }
                        }
                    }
                }
            }
            Some(signal) = name_changed.next() => {
                if let Ok(args) = signal.args() {
                    if args.name == "org.freedesktop.ModemManager1" {
                        if args.new_owner.as_deref().unwrap_or("").is_empty() {
                            info!("ModemManager disappeared from bus");
                            state.monitored_modems.lock().await.clear();
                            state.modem_caps.lock().await.clear();
                            *state.preferred_modem_path.lock().await = None;
                            state.voice_available.store(false, Ordering::Relaxed);
                            state.sms_available.store(false, Ordering::Relaxed);
                            let ctxt = service_ref.signal_context();
                            if let Err(e) = PhoneService::availability_changed(ctxt, false).await {
                                warn!("emit AvailabilityChanged(false) on MM exit: {:#}", e);
                            }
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
    // Deduplicate: skip if we already have a monitor task for this modem.
    let first_modem = {
        let mut monitored = state.monitored_modems.lock().await;
        if monitored.contains(modem_path) {
            debug!(modem_path, "already monitoring this modem, skipping");
            return Ok(());
        }
        let was_empty = monitored.is_empty();
        monitored.insert(modem_path.to_string());
        was_empty
    };

    // Detect capabilities: voice requires POTS (0x01), CDMA/EVDO (0x02), or
    // GSM/UMTS (0x04).  SMS works on any modem including data-only ones.
    // Score: 2 = voice+SMS, 1 = SMS-only.  Track per-modem so we can pick
    // the most capable one when multiple modems are present.
    let has_voice = read_modem_voice_capability(conn, modem_path).await;
    let score: u8 = if has_voice { 2 } else { 1 };
    {
        let mut caps = state.modem_caps.lock().await;
        caps.insert(modem_path.to_string(), score);
        let best = best_modem_path(&caps);
        let best_score = best.as_deref().and_then(|p| caps.get(p).copied()).unwrap_or(0);
        *state.preferred_modem_path.lock().await = best;
        state.voice_available.store(best_score >= 2, Ordering::Relaxed);
        state.sms_available.store(best_score >= 1, Ordering::Relaxed);
    }
    info!(modem_path, has_voice, score, "modem capabilities updated");

    if first_modem {
        let ctxt = service_ref.signal_context();
        if let Err(e) = PhoneService::availability_changed(ctxt, true).await {
            warn!(modem_path, "emit AvailabilityChanged(true): {:#}", e);
        }
    }

    // Spawn the call + SMS monitors for this modem.
    let conn_clone = conn.clone();
    let state_clone = state.clone();
    let sref_clone = service_ref.clone();
    let mp = modem_path.to_string();
    let state_cleanup = state.clone();
    let mp_cleanup = mp.clone();
    tokio::spawn(async move {
        if let Err(e) = monitor_modem(conn_clone, &mp, state_clone, sref_clone).await {
            error!(modem_path = mp, "monitor_modem exited: {:#}", e);
        }
        state_cleanup.monitored_modems.lock().await.remove(&mp_cleanup);
    });

    Ok(())
}

/// Return the path of the modem with the highest capability score, or None if
/// the map is empty.  Ties are broken arbitrarily (max_by_key picks one).
fn best_modem_path(caps: &std::collections::HashMap<String, u8>) -> Option<String> {
    caps.iter()
        .max_by_key(|(_, &score)| score)
        .map(|(path, _)| path.clone())
}

/// Return whether the modem has hardware voice support.
/// Uses the Ports property: an AUDIO port (MM_MODEM_PORT_TYPE_AUDIO = 8) indicates
/// a hardware voice path is present.  This is more reliable than CurrentCapabilities,
/// which reports GSM/UMTS for data-only modems (e.g. Quectel RM520N-GL) even though
/// they have no audio codec.  Returns false on any error (safe default).
async fn read_modem_voice_capability(conn: &Connection, modem_path: &str) -> bool {
    const MM_MODEM_PORT_TYPE_AUDIO: u32 = 8;

    let builder = match ModemProxy::builder(conn).path(modem_path) {
        Ok(b) => b,
        Err(e) => {
            warn!(modem_path, "ModemProxy path error: {:#}", e);
            return false;
        }
    };
    let proxy = match builder.build().await {
        Ok(p) => p,
        Err(e) => {
            warn!(modem_path, "build ModemProxy: {:#}", e);
            return false;
        }
    };
    match proxy.ports().await {
        Ok(ports) => {
            let has_audio = ports.iter().any(|(_, t)| *t == MM_MODEM_PORT_TYPE_AUDIO);
            debug!(modem_path, has_audio, "Ports read for voice detection");
            has_audio
        }
        Err(e) => {
            warn!(modem_path, "Ports property: {:#}", e);
            false
        }
    }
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
        let notif_handles = notification::notify_all_users(
            &state.system_conn,
            &format!("Incoming call from {}", number),
            "Use Answer or Decline to respond.",
            &[("answer", "Answer"), ("decline", "Decline")],
            "Phone",
        )
        .await
        .unwrap_or_default();

        // Spawn a task per notification to handle the user response.
        for (_uid, child) in notif_handles {
            let s = state.clone();
            let cp = call_path.to_string();
            let sys = state.system_conn.clone();
            tokio::spawn(async move {
                handle_notification_response(child, &cp, &s, &sys).await;
            });
        }
    }

    // Spawn a state-change monitor for this call unless dial() already started one.
    // The monitored_calls guard inside monitor_call_state also prevents duplicates,
    // but checking here avoids an unnecessary tokio::spawn.
    let already_monitored = state.monitored_calls.lock().await.contains(call_path);
    if !already_monitored {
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
    }

    Ok(())
}

pub(crate) async fn monitor_call_state(
    conn: Connection,
    call_path: &str,
    number: &str,
    state: Arc<SharedState>,
    service_ref: InterfaceRef<PhoneService>,
    modem_path: &str,
) -> Result<()> {
    // Register this call as being monitored; skip if already handled (e.g. dial()
    // spawned us directly and CallAdded also fires).
    {
        let mut mc = state.monitored_calls.lock().await;
        if mc.contains(call_path) {
            debug!(call_path, "already monitoring this call, skipping duplicate");
            return Ok(());
        }
        mc.insert(call_path.to_string());
    }

    let call_proxy = CallProxy::builder(&conn)
        .path(call_path)
        .map_err(|e| anyhow::anyhow!("call path: {}", e))?
        .build()
        .await
        .context("build CallProxy for state monitor")?;

    // Check current state before subscribing to handle the race where the call
    // has already terminated by the time this monitor starts.
    let initial_state = call_proxy.state().await.unwrap_or(-1);
    if initial_state == MM_CALL_STATE_TERMINATED {
        warn!(call_path, "call already in TERMINATED state, cleaning up");
        on_call_terminated(call_path, number, &state, &service_ref).await;
        return Ok(());
    }

    let mut state_changed = call_proxy
        .receive_state_changed()
        .await
        .map_err(|e| anyhow::anyhow!("subscribe StateChanged: {}", e))?;

    let mut reached_terminal = false;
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
                reached_terminal = true;
                break;
            }
            _ => {}
        }
    }

    // If the stream ended without a TERMINATED signal (MM removed the call object
    // without a proper state transition, or the modem disconnected), clean up so
    // the DB record is not left as "ongoing" indefinitely.
    if !reached_terminal {
        warn!(call_path, "call state stream ended without TERMINATED signal, cleaning up");
        on_call_terminated(call_path, number, &state, &service_ref).await;
    }

    state.monitored_calls.lock().await.remove(call_path);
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
            .get_call_disposition(call.db_id)
            .ok()
            .flatten()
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
    child: tokio::process::Child,
    call_path: &str,
    state: &Arc<SharedState>,
    system_conn: &Connection,
) {
    match notification::wait_for_action(child, 60).await {
        Some(action) => {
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
        None => {
            debug!(call_path, "notification timed out or was dismissed");
        }
    }
}

// ── SMS handling ──────────────────────────────────────────────────────────────

async fn handle_sms_added(
    conn: &Connection,
    sms_path: &str,
    state: &Arc<SharedState>,
    service_ref: &InterfaceRef<PhoneService>,
    _modem_path: &str,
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
        .add_sms(&number, &text, "incoming", &now)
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

    let notif_handles = notification::notify_all_users(
        &state.system_conn,
        &format!("SMS from {}", number),
        &preview,
        &[("view", "View")],
        "Phone",
    )
    .await
    .unwrap_or_else(|e| { warn!(sms_path, "send SMS notification: {:#}", e); vec![] });

    // Open the phone panel to the relevant thread when the user taps "View".
    for (uid, child) in notif_handles {
        let n = number.clone();
        tokio::spawn(async move {
            match notification::wait_for_action(child, 300).await {
                Some(action) if action == "view" => {
                    info!(number = n, "SMS notification 'view' action");
                    let runtime_dir = format!("/run/user/{}", uid);
                    let wayland_display = read_user_env(uid, "WAYLAND_DISPLAY")
                        .unwrap_or_else(|| "wayland-1".to_string());
                    let _ = tokio::task::spawn_blocking(move || {
                        let _ = std::process::Command::new("qs")
                            .args(["-c", "noctalia-shell", "ipc", "call",
                                   "plugin:phone-ui", "openThread", &n])
                            .env("XDG_RUNTIME_DIR", &runtime_dir)
                            .env("WAYLAND_DISPLAY", &wayland_display)
                            .uid(uid)
                            .gid(uid)
                            .status();
                    });
                }
                Some(action) => {
                    warn!(number = n, action, "unexpected SMS notification action");
                }
                None => {}
            }
        });
    }

    Ok(())
}

// ── Utility ───────────────────────────────────────────────────────────────────

/// Read a single env var from /proc/{pid}/environ for the first process owned by `uid`.
fn read_user_env(uid: u32, var: &str) -> Option<String> {
    let prefix = format!("{}=", var);
    let entries = std::fs::read_dir("/proc").ok()?;
    for entry in entries.flatten() {
        let pid_str = entry.file_name();
        let pid_str = pid_str.to_string_lossy();
        if !pid_str.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        // Check owner via /proc/{pid}/status
        let status = std::fs::read_to_string(format!("/proc/{}/status", pid_str)).unwrap_or_default();
        let owned = status.lines().any(|l| {
            l.starts_with("Uid:") && l.split_whitespace().nth(1).and_then(|s| s.parse::<u32>().ok()) == Some(uid)
        });
        if !owned {
            continue;
        }
        let environ = std::fs::read(format!("/proc/{}/environ", pid_str)).unwrap_or_default();
        for chunk in environ.split(|&b| b == 0) {
            if let Ok(s) = std::str::from_utf8(chunk) {
                if let Some(val) = s.strip_prefix(&prefix) {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

async fn find_active_user_uid(system_conn: &Connection) -> Option<u32> {
    notification::find_active_sessions(system_conn)
        .await
        .ok()?
        .into_iter()
        .next()
        .map(|s| s.uid)
}
