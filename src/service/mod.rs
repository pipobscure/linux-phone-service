pub mod phone_service;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, OnceLock};

use chrono::{DateTime, Utc};
use tokio::sync::Mutex;
use zbus::object_server::InterfaceRef;
use zbus::Connection;

use crate::audio::AudioSession;
use crate::service::phone_service::PhoneService;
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

// ── SharedState ──────────────────────────────────────────────────────────────

/// State shared between the DBUS interface implementation and the modem monitor.
pub struct SharedState {
    pub storage: Storage,
    pub system_conn: Connection,
    /// Paths of modems that currently have an active monitor task.
    /// Used only for deduplication — no metadata is cached here.
    pub monitored_modems: Arc<Mutex<HashSet<String>>>,
    /// Maps call object-path → ActiveCall.
    pub active_calls: Arc<Mutex<HashMap<String, ActiveCall>>>,
    /// Maps notification-id → PendingAction.
    pub pending_notifications: Arc<Mutex<HashMap<u32, PendingAction>>>,
    /// Call paths currently being monitored by monitor_call_state.
    /// Prevents duplicate monitors when dial() spawns one and CallAdded fires too.
    pub monitored_calls: Arc<Mutex<HashSet<String>>>,
    /// Set once after D-Bus registration; used by dial() to spawn call monitors.
    pub service_ref: OnceLock<InterfaceRef<PhoneService>>,
    /// True when the current modem supports circuit-switched or CDMA voice.
    pub voice_available: Arc<AtomicBool>,
    /// True when a modem is present (SMS works on all modems including data-only).
    pub sms_available: Arc<AtomicBool>,
    /// Capability score per modem path: 2 = voice+SMS, 1 = SMS-only.
    /// Used to select the most capable modem when multiple are present.
    pub modem_caps: Arc<Mutex<HashMap<String, u8>>>,
    /// Object path of the modem with the highest capability score.
    /// Updated whenever a modem is added or removed.
    pub preferred_modem_path: Arc<Mutex<Option<String>>>,
}

impl SharedState {
    pub fn new(storage: Storage, system_conn: Connection) -> Arc<Self> {
        Arc::new(Self {
            storage,
            system_conn,
            monitored_modems: Arc::new(Mutex::new(HashSet::new())),
            active_calls: Arc::new(Mutex::new(HashMap::new())),
            pending_notifications: Arc::new(Mutex::new(HashMap::new())),
            monitored_calls: Arc::new(Mutex::new(HashSet::new())),
            service_ref: OnceLock::new(),
            voice_available: Arc::new(AtomicBool::new(false)),
            sms_available: Arc::new(AtomicBool::new(false)),
            modem_caps: Arc::new(Mutex::new(HashMap::new())),
            preferred_modem_path: Arc::new(Mutex::new(None)),
        })
    }
}
