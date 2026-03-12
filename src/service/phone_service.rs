use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::Arc;

use serde_json;
use tracing::info;
use zbus::object_server::SignalContext;
use zbus::zvariant::Value;
use zbus::{interface, Connection};

use crate::dbus_interfaces::modem_manager::{
    MessagingProxy, ObjectManagerProxy, SmsProxy, VoiceProxy, CallProxy,
};
use crate::error::to_fdo_error;
use crate::service::{ActiveCall, CallDirection, SharedState};

/// The main DBUS service object, registered at `/fyi/ordner/Phone`.
pub struct PhoneService {
    pub state: Arc<SharedState>,
}

impl PhoneService {
    pub fn new(state: Arc<SharedState>) -> Self {
        Self { state }
    }
}

/// Return the path of the preferred (most-capable) modem, falling back to a
/// live ModemManager query if the preferred path is not yet cached.
async fn find_active_modem_path(conn: &Connection, state: &SharedState) -> zbus::fdo::Result<String> {
    // Fast path: use the capability-ranked preferred modem tracked by the monitor.
    if let Some(path) = state.preferred_modem_path.lock().await.clone() {
        return Ok(path);
    }
    // Fallback: query ModemManager directly (e.g. called before the monitor ran).
    let obj_mgr = ObjectManagerProxy::new(conn)
        .await
        .map_err(|e| zbus::fdo::Error::Failed(format!("ObjectManagerProxy: {}", e)))?;
    let objects = obj_mgr
        .get_managed_objects()
        .await
        .map_err(|e| zbus::fdo::Error::Failed(format!("GetManagedObjects: {}", e)))?;
    objects
        .into_iter()
        .filter_map(|(path, ifaces)| {
            if ifaces.contains_key("org.freedesktop.ModemManager1.Modem") {
                Some(path.to_string())
            } else {
                None
            }
        })
        .next()
        .ok_or_else(|| zbus::fdo::Error::Failed("no modem available".into()))
}

#[interface(name = "fyi.ordner.Phone")]
impl PhoneService {
    // ── Signals ──────────────────────────────────────────────────────────────

    /// Emitted when an incoming call arrives.
    #[zbus(signal)]
    pub async fn incoming_call(
        ctxt: &SignalContext<'_>,
        number: &str,
        call_path: &str,
    ) -> zbus::Result<()>;

    /// Emitted whenever a call changes state.
    #[zbus(signal)]
    pub async fn call_state_changed(
        ctxt: &SignalContext<'_>,
        call_path: &str,
        old_state: i32,
        new_state: i32,
    ) -> zbus::Result<()>;

    /// Emitted when a call finishes.
    #[zbus(signal)]
    pub async fn call_ended(
        ctxt: &SignalContext<'_>,
        call_path: &str,
        number: &str,
        disposition: &str,
    ) -> zbus::Result<()>;

    /// Emitted when an incoming SMS is received.
    #[zbus(signal)]
    pub async fn incoming_sms(
        ctxt: &SignalContext<'_>,
        number: &str,
        text: &str,
        message_id: i64,
    ) -> zbus::Result<()>;

    /// Emitted when phone availability changes (modem appears or disappears).
    #[zbus(signal)]
    pub async fn availability_changed(
        ctxt: &SignalContext<'_>,
        available: bool,
    ) -> zbus::Result<()>;

    // ── Methods ───────────────────────────────────────────────────────────────

    /// Returns true if at least one modem is currently available. Always queries live.
    pub async fn has_modem(&self) -> zbus::fdo::Result<bool> {
        Ok(find_active_modem_path(&self.state.system_conn, &self.state).await.is_ok())
    }

    /// Returns (voice_available, sms_available).
    /// voice_available is true only when the modem supports circuit-switched voice
    /// (POTS / CDMA / GSM-UMTS capability).  sms_available is true whenever any
    /// modem is present, because data-only modems can still send/receive SMS.
    pub async fn get_capabilities(&self) -> zbus::fdo::Result<(bool, bool)> {
        let voice = self.state.voice_available.load(Ordering::Relaxed);
        let sms = self.state.sms_available.load(Ordering::Relaxed);
        Ok((voice, sms))
    }

    /// Initiate an outgoing voice call. Returns the ModemManager Call object path.
    pub async fn dial(&self, number: String) -> zbus::fdo::Result<String> {
        info!(number, "Dial requested");
        let modem_path = find_active_modem_path(&self.state.system_conn, &self.state).await?;

        let voice = VoiceProxy::builder(&self.state.system_conn)
            .path(modem_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(format!("voice proxy path: {}", e)))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("build VoiceProxy: {}", e)))?;

        let mut props: HashMap<String, Value<'_>> = HashMap::new();
        props.insert("number".into(), Value::Str(number.as_str().into()));

        let call_path = voice
            .create_call(props)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("CreateCall: {}", e)))?;

        let now = chrono::Utc::now();
        let db_id = self
            .state
            .storage
            .add_call(&number, "outgoing", "ongoing", &now)
            .map_err(to_fdo_error)?;

        let call_path_str = call_path.to_string();

        {
            let mut active = self.state.active_calls.lock().await;
            active.insert(
                call_path_str.clone(),
                ActiveCall {
                    call_path: call_path_str.clone(),
                    number: number.clone(),
                    direction: CallDirection::Outgoing,
                    db_id,
                    audio_session: None,
                    started_at: now,
                },
            );
        }

        // Spawn: Start() the call (CreateCall only creates the object) and monitor state.
        // Both are fire-and-forget so Dial() returns immediately to the caller.
        if let Some(sref) = self.state.service_ref.get() {
            let conn = self.state.system_conn.clone();
            let cp = call_path_str.clone();
            let num = number.clone();
            let st = self.state.clone();
            let sref = sref.clone();
            let mp = modem_path.clone();
            tokio::spawn(async move {
                // Start() initiates actual dialling; run before the state monitor.
                match CallProxy::builder(&conn)
                    .path(cp.as_str())
                    .and_then(|b| Ok(b))
                    .ok()
                {
                    Some(builder) => match builder.build().await {
                        Ok(proxy) => {
                            if let Err(e) = proxy.start().await {
                                tracing::warn!(call_path = cp, "Call.Start failed: {:#}", e);
                            }
                        }
                        Err(e) => tracing::warn!(call_path = cp, "build CallProxy for Start: {:#}", e),
                    },
                    None => tracing::warn!(call_path = cp, "CallProxy builder failed for Start"),
                }
                if let Err(e) =
                    crate::modem::monitor_call_state(conn, &cp, &num, st, sref, &mp).await
                {
                    tracing::error!(call_path = cp, "monitor_call_state (dial): {:#}", e);
                }
            });
        }

        info!(number, call_path = call_path_str, "outgoing call created");
        Ok(call_path_str)
    }

    /// Hang up a call by its ModemManager object path.
    pub async fn hangup_call(&self, call_path: String) -> zbus::fdo::Result<()> {
        info!(call_path, "HangupCall requested");
        let call_proxy = CallProxy::builder(&self.state.system_conn)
            .path(call_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        call_proxy
            .hangup()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Hangup: {}", e)))?;
        Ok(())
    }

    /// Answer an incoming call.
    pub async fn answer_call(&self, call_path: String) -> zbus::fdo::Result<()> {
        info!(call_path, "AnswerCall requested");
        let call_proxy = CallProxy::builder(&self.state.system_conn)
            .path(call_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        call_proxy
            .accept()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Accept: {}", e)))?;
        Ok(())
    }

    /// Send an SMS. Returns the database message id.
    pub async fn send_sms(&self, number: String, text: String) -> zbus::fdo::Result<i64> {
        info!(number, "SendSms requested");
        let modem_path = find_active_modem_path(&self.state.system_conn, &self.state).await?;

        let messaging = MessagingProxy::builder(&self.state.system_conn)
            .path(modem_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        let mut props: HashMap<String, Value<'_>> = HashMap::new();
        props.insert("number".into(), Value::Str(number.as_str().into()));
        props.insert("text".into(), Value::Str(text.as_str().into()));

        let sms_path = messaging
            .create(props)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Messaging.Create: {}", e)))?;

        let sms_proxy = SmsProxy::builder(&self.state.system_conn)
            .path(sms_path.as_ref())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;

        sms_proxy
            .send()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Sms.Send: {}", e)))?;

        let now = chrono::Utc::now();
        let db_id = self
            .state
            .storage
            .add_sms(&number, &text, "outgoing", &now)
            .map_err(to_fdo_error)?;

        Ok(db_id)
    }

    /// Return JSON-encoded call history. `limit = 0` means all records.
    pub async fn get_call_history(&self, limit: u32) -> zbus::fdo::Result<String> {
        let lim = if limit == 0 { None } else { Some(limit) };
        let records = self.state.storage.get_calls(lim).map_err(to_fdo_error)?;
        serde_json::to_string(&records).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Return JSON-encoded SMS history. `limit = 0` means all records.
    pub async fn get_sms_history(&self, limit: u32) -> zbus::fdo::Result<String> {
        let lim = if limit == 0 { None } else { Some(limit) };
        let records = self.state.storage.get_messages(lim).map_err(to_fdo_error)?;
        serde_json::to_string(&records).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Mark an SMS message as read.
    pub async fn mark_sms_read(&self, message_id: i64) -> zbus::fdo::Result<()> {
        self.state
            .storage
            .mark_sms_read(message_id)
            .map_err(to_fdo_error)
    }

    /// Delete a single call record.
    pub async fn delete_call_record(&self, record_id: i64) -> zbus::fdo::Result<()> {
        self.state
            .storage
            .delete_call(record_id)
            .map_err(to_fdo_error)
    }

    /// Delete a single SMS record.
    pub async fn delete_sms_record(&self, message_id: i64) -> zbus::fdo::Result<()> {
        self.state
            .storage
            .delete_message(message_id)
            .map_err(to_fdo_error)
    }

    /// Delete all call records.
    pub async fn clear_call_history(&self) -> zbus::fdo::Result<()> {
        self.state
            .storage
            .clear_call_history()
            .map_err(to_fdo_error)
    }
}
