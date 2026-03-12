use std::collections::HashMap;

use zbus::proxy;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};

/// org.freedesktop.DBus.ObjectManager — used to enumerate ModemManager objects.
#[proxy(
    interface = "org.freedesktop.DBus.ObjectManager",
    default_service = "org.freedesktop.ModemManager1",
    default_path = "/org/freedesktop/ModemManager1"
)]
pub trait ObjectManager {
    /// Returns a map of object-path → interface-name → property-name → value.
    fn get_managed_objects(
        &self,
    ) -> zbus::Result<HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>>>;

    #[zbus(signal)]
    fn interfaces_added(
        &self,
        object_path: OwnedObjectPath,
        interfaces_and_properties: HashMap<String, HashMap<String, OwnedValue>>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    fn interfaces_removed(
        &self,
        object_path: OwnedObjectPath,
        interfaces: Vec<String>,
    ) -> zbus::Result<()>;
}

/// org.freedesktop.ModemManager1.Modem
#[proxy(
    interface = "org.freedesktop.ModemManager1.Modem",
    default_service = "org.freedesktop.ModemManager1"
)]
pub trait Modem {
    /// Enable or disable the modem.
    fn enable(&self, enable: bool) -> zbus::Result<()>;

    #[zbus(property)]
    fn power_state(&self) -> zbus::Result<u32>;

    /// Modem state as a signed integer (see MM_MODEM_STATE).
    #[zbus(property)]
    fn state(&self) -> zbus::Result<i32>;

    #[zbus(property)]
    fn equipment_identifier(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn manufacturer(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn model(&self) -> zbus::Result<String>;

    /// Bitmask of current capabilities (MM_MODEM_CAPABILITY).
    /// POTS=0x01, CDMA/EVDO=0x02, GSM/UMTS=0x04, LTE=0x08, 5GNR=0x40.
    #[zbus(property)]
    fn current_capabilities(&self) -> zbus::Result<u32>;

    /// Array of (port-name, port-type) pairs.
    /// MM_MODEM_PORT_TYPE: NET=2, AT=3, QCDM=4, GPS=5, QMI=6, MBIM=7, AUDIO=8, IGNORED=9.
    /// Presence of an AUDIO (type 8) port indicates hardware voice support.
    #[zbus(property)]
    fn ports(&self) -> zbus::Result<Vec<(String, u32)>>;
}

/// org.freedesktop.ModemManager1.Modem.Voice
#[proxy(
    interface = "org.freedesktop.ModemManager1.Modem.Voice",
    default_service = "org.freedesktop.ModemManager1"
)]
pub trait Voice {
    /// Create (and initiate) an outgoing call.
    fn create_call(
        &self,
        properties: HashMap<String, Value<'_>>,
    ) -> zbus::Result<OwnedObjectPath>;

    /// Return the object paths of all current Call objects.
    fn list_calls(&self) -> zbus::Result<Vec<OwnedObjectPath>>;

    #[zbus(signal)]
    fn call_added(&self, path: OwnedObjectPath, properties: HashMap<String, OwnedValue>) -> zbus::Result<()>;

    #[zbus(signal)]
    fn call_deleted(&self, path: OwnedObjectPath) -> zbus::Result<()>;
}

// The Call proxy lives in its own submodule to avoid name collisions between
// the `state` *property* change receiver and the `StateChanged` *signal* receiver.
pub mod call {
    use super::*;

    /// org.freedesktop.ModemManager1.Call
    #[proxy(
        interface = "org.freedesktop.ModemManager1.Call",
        default_service = "org.freedesktop.ModemManager1"
    )]
    pub trait Call {
        /// Start an outgoing call (must be called after CreateCall).
        fn start(&self) -> zbus::Result<()>;

        /// Accept an incoming call.
        fn accept(&self) -> zbus::Result<()>;

        /// Hang up the call.
        fn hangup(&self) -> zbus::Result<()>;

        /// Call state (MM_CALL_STATE):
        ///  0=Unknown 1=Dialing 2=Ringing-out 3=Ringing-in 4=Active 5=Held 6=Waiting 7=Terminated
        #[zbus(property(emits_changed_signal = "false"))]
        fn state(&self) -> zbus::Result<i32>;

        /// Remote phone number.
        #[zbus(property(emits_changed_signal = "false"))]
        fn number(&self) -> zbus::Result<String>;

        /// Call direction: 0=Incoming 1=Outgoing (MM_CALL_DIRECTION).
        #[zbus(property(emits_changed_signal = "false"))]
        fn direction(&self) -> zbus::Result<i32>;

        /// Emitted whenever the call state changes.
        #[zbus(signal)]
        fn state_changed(&self, old_state: i32, new_state: i32, reason: u32) -> zbus::Result<()>;
    }
}

pub use call::CallProxy;

/// org.freedesktop.ModemManager1.Modem.Messaging
#[proxy(
    interface = "org.freedesktop.ModemManager1.Modem.Messaging",
    default_service = "org.freedesktop.ModemManager1"
)]
pub trait Messaging {
    /// Create a new outgoing SMS object. Returns the object path.
    fn create(&self, properties: HashMap<String, Value<'_>>) -> zbus::Result<OwnedObjectPath>;

    /// List all SMS object paths.
    fn list(&self) -> zbus::Result<Vec<OwnedObjectPath>>;

    #[zbus(signal)]
    fn added(&self, path: OwnedObjectPath, received: bool) -> zbus::Result<()>;

    #[zbus(signal)]
    fn deleted(&self, path: OwnedObjectPath) -> zbus::Result<()>;
}

/// org.freedesktop.ModemManager1.Sms
#[proxy(
    interface = "org.freedesktop.ModemManager1.Sms",
    default_service = "org.freedesktop.ModemManager1"
)]
pub trait Sms {
    fn send(&self) -> zbus::Result<()>;

    #[zbus(property)]
    fn number(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn text(&self) -> zbus::Result<String>;

    #[zbus(property)]
    fn state(&self) -> zbus::Result<u32>;
}

// ── Convenience helpers ──────────────────────────────────────────────────────

/// Parse an object-path string into an `OwnedObjectPath`.
pub fn parse_path(s: &str) -> anyhow::Result<OwnedObjectPath> {
    Ok(ObjectPath::try_from(s)
        .map_err(|e| anyhow::anyhow!("invalid object path {:?}: {}", s, e))?
        .into())
}
