pub mod phone_service;

use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use tokio::sync::Mutex;
use zbus::Connection;

use crate::audio::AudioSession;
use crate::storage::Storage;

// ── Call direction (mirrors MM_CALL_DIRECTION) ───────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Incoming,
    Outgoing,
}

impl CallDirection {
    pub fn as_str(&self) -> &'static str {
        match self {
            CallDirection::Incoming => "incoming",
            CallDirection::Outgoing => "outgoing",
        }
    }
}

impl From<i32> for CallDirection {
    fn from(v: i32) -> Self {
        match v {
            1 => CallDirection::Outgoing,
            _ => CallDirection::Incoming,
        }
    }
}

// ── ActiveCall ───────────────────────────────────────────────────────────────

/// Runtime state for a call that is currently in progress.
#[derive(Debug)]
pub struct ActiveCall {
    pub call_path: String,
    pub number: String,
    pub direction: CallDirection,
    /// Row id in the `calls` table.
    pub db_id: i64,
    pub audio_session: Option<AudioSession>,
    pub started_at: DateTime<Utc>,
}

// ── PendingAction ────────────────────────────────────────────────────────────

/// Records that we sent a notification for a call / SMS and are waiting for
/// the user to interact with it.
#[derive(Debug)]
pub struct PendingAction {
    pub call_path: Option<String>,
    pub session_conn: Connection,
}

// ── ModemInfo ────────────────────────────────────────────────────────────────

/// Serialisable summary of a modem, returned by `GetModems`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModemInfo {
    pub path: String,
    pub manufacturer: String,
    pub model: String,
    pub equipment_id: String,
    pub state: i32,
}

// ── SharedState ──────────────────────────────────────────────────────────────

/// State shared between the DBUS interface implementation and the modem monitor.
pub struct SharedState {
    pub storage: Storage,
    pub system_conn: Connection,
    /// Maps modem-path → ModemInfo for all currently known modems.
    pub known_modems: Arc<Mutex<HashMap<String, ModemInfo>>>,
    /// Maps call object-path → ActiveCall.
    pub active_calls: Arc<Mutex<HashMap<String, ActiveCall>>>,
    /// Maps notification-id → PendingAction.
    pub pending_notifications: Arc<Mutex<HashMap<u32, PendingAction>>>,
}

impl SharedState {
    pub fn new(storage: Storage, system_conn: Connection) -> Arc<Self> {
        Arc::new(Self {
            storage,
            system_conn,
            known_modems: Arc::new(Mutex::new(HashMap::new())),
            active_calls: Arc::new(Mutex::new(HashMap::new())),
            pending_notifications: Arc::new(Mutex::new(HashMap::new())),
        })
    }
}
