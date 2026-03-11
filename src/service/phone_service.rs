use std::collections::HashMap;
use std::sync::Arc;

use serde_json;
use tracing::info;
use zbus::object_server::SignalContext;
use zbus::zvariant::Value;
use zbus::interface;

use crate::dbus_interfaces::modem_manager::{ModemProxy, VoiceProxy, MessagingProxy, SmsProxy, CallProxy};
use crate::error::to_fdo_error;
use crate::service::{ActiveCall, CallDirection, ModemInfo, SharedState};

/// The main DBUS service object, registered at `/fyi/ordner/Phone`.
pub struct PhoneService {
    pub state: Arc<SharedState>,
}

impl PhoneService {
    pub fn new(state: Arc<SharedState>) -> Self {
        Self { state }
    }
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

    /// Emitted when a new modem is detected.
    #[zbus(signal)]
    pub async fn modem_added(
        ctxt: &SignalContext<'_>,
        modem_path: &str,
    ) -> zbus::Result<()>;

    /// Emitted when a modem disappears.
    #[zbus(signal)]
    pub async fn modem_removed(
        ctxt: &SignalContext<'_>,
        modem_path: &str,
    ) -> zbus::Result<()>;

    // ── Methods ───────────────────────────────────────────────────────────────

    /// Initiate an outgoing voice call. Returns the ModemManager Call object path.
    pub async fn dial(&self, number: String) -> zbus::fdo::Result<String> {
        info!(number, "Dial requested");
        let modems = self.state.known_modems.lock().await;
        let modem_path = modems
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| zbus::fdo::Error::Failed("no modem available".into()))?;
        drop(modems);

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

        // Record the outgoing call in the database.
        let now = chrono::Utc::now();
        let db_id = self
            .state
            .storage
            .add_call(&number, "outgoing", "ongoing", &now)
            .map_err(to_fdo_error)?;

        let call_path_str = call_path.to_string();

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
        let modems = self.state.known_modems.lock().await;
        let modem_path = modems
            .keys()
            .next()
            .cloned()
            .ok_or_else(|| zbus::fdo::Error::Failed("no modem available".into()))?;
        drop(modems);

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
            .add_sms(
                &number,
                &text,
                "outgoing",
                &now,
                Some(sms_path.as_str()),
            )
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

    /// Return JSON-encoded list of known modems.
    pub async fn get_modems(&self) -> zbus::fdo::Result<String> {
        let modems = self.state.known_modems.lock().await;
        let list: Vec<&ModemInfo> = modems.values().collect();
        serde_json::to_string(&list).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Enable a modem.
    pub async fn enable_modem(&self, modem_path: String) -> zbus::fdo::Result<()> {
        info!(modem_path, "EnableModem requested");
        let proxy = ModemProxy::builder(&self.state.system_conn)
            .path(modem_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        proxy
            .enable(true)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Enable: {}", e)))
    }

    /// Disable a modem.
    pub async fn disable_modem(&self, modem_path: String) -> zbus::fdo::Result<()> {
        info!(modem_path, "DisableModem requested");
        let proxy = ModemProxy::builder(&self.state.system_conn)
            .path(modem_path.as_str())
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?
            .build()
            .await
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        proxy
            .enable(false)
            .await
            .map_err(|e| zbus::fdo::Error::Failed(format!("Disable: {}", e)))
    }
}
