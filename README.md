# phone-service

A system-level D-Bus service for Linux that provides voice call and SMS handling via [ModemManager](https://www.freedesktop.org/wiki/Software/ModemManager/). Written in Rust.

## What it does

`phone-service` sits between ModemManager and your desktop. It watches for LTE/5G modems, handles incoming and outgoing calls and SMS messages, routes call audio through PipeWire, sends desktop notifications (compatible with any freedesktop notification daemon — Niri/Nocturia, Mako, Dunst, GNOME, KDE, etc.), and keeps a persistent history of all activity.

```
ModemManager ──── phone-service ──── D-Bus (system bus: fyi.ordner.Phone)
                       │
                       ├── Desktop notifications (per-user session bus)
                       ├── PipeWire audio routing (voice calls)
                       └── SQLite history (/var/lib/phone-service/phone.db)
```

## Requirements

- Linux with systemd
- [ModemManager](https://www.freedesktop.org/wiki/Software/ModemManager/) (`systemctl enable --now ModemManager`)
- A freedesktop-compatible notification daemon (Mako, Dunst, GNOME Shell, etc.)
- PipeWire (for call audio)
- Rust toolchain (to build)

## Installation

```bash
git clone https://github.com/pipobscure/linux-phone-service
cd linux-phone-service
sudo bash install.sh
```

The install script builds a release binary, installs it to `/usr/local/bin/`, installs the systemd unit and D-Bus policy, creates the state directory, and starts the service.

After installation:

```bash
systemctl status phone-service        # check it's running
journalctl -fu phone-service          # follow logs
```

## How it works

### Modem detection

On startup the service calls `GetManagedObjects` on ModemManager's object manager to find all connected modems. It then watches `InterfacesAdded` / `InterfacesRemoved` to handle modems being plugged in or removed at runtime. Each detected modem gets its own voice and SMS monitor.

### Incoming calls

When ModemManager emits a `CallAdded` signal with direction=incoming and state=ringing-in, the service:

1. Stores a call record in SQLite with disposition `ongoing`
2. Emits an `IncomingCall` D-Bus signal on the system bus
3. Sends a desktop notification to all active graphical user sessions with **Answer** and **Decline** action buttons
4. Waits for the user to respond via the notification or via a direct `AnswerCall`/`HangupCall` D-Bus call

When the call is answered:
- PipeWire audio routing is set up between the modem's audio node and the default system sink/source
- The call record is updated to `answered`

When the call ends (for any reason):
- Audio routing is torn down
- The call record is finalised with end time and duration
- Disposition is set to `answered`, `missed` (never answered), or `declined`
- A `CallEnded` signal is emitted

### Outgoing calls

Calling `Dial` on the service creates a ModemManager call object, records it in SQLite as `outgoing`/`ongoing`, and returns the ModemManager call path. Audio is routed automatically when the remote side answers (state transitions to active).

### SMS

Incoming SMS messages are caught via ModemManager's `Messaging.Added` signal. The service:
1. Reads the number and text from the SMS object
2. Stores it in SQLite as `incoming`/unread
3. Emits an `IncomingSms` D-Bus signal
4. Sends a desktop notification showing the sender and a preview of the message

Outgoing SMS is sent by calling `SendSms` on the service, which creates a ModemManager SMS object, sends it, and stores the record as `outgoing`.

### Desktop notifications

The service runs on the system bus but needs to reach user sessions. It uses systemd-logind to enumerate active graphical sessions (Wayland or X11), then connects to each user's session bus at `/run/user/{uid}/bus` to send notifications via `org.freedesktop.Notifications`. This means notifications work for every logged-in user simultaneously without any per-user daemon needed.

### Audio routing

When a call becomes active, the service runs `pw-link` to connect the modem's PipeWire audio node to the system's default sink and source. The links are torn down when the call ends. Audio setup failure is non-fatal — the call continues, just without audio routing.

### Persistence

All history is stored in a SQLite database at `/var/lib/phone-service/phone.db`.

**Calls table** — records every call with:
- `direction`: `incoming` or `outgoing`
- `disposition`: `answered`, `missed`, `declined`, or `ongoing` (in-progress)
- `started_at`, `ended_at` (ISO 8601 UTC)
- `duration_seconds`

**SMS table** — records every message with:
- `direction`: `incoming` or `outgoing`
- `is_read`: updated when `MarkSmsRead` is called
- `sent_at` (ISO 8601 UTC)

---

## D-Bus Interface

**Service:** `fyi.ordner.Phone`
**Object path:** `/fyi/ordner/Phone`
**Bus:** system

### Signals

| Signal | Arguments | Description |
|--------|-----------|-------------|
| `IncomingCall` | `number: s`, `call_path: s` | Fired when a voice call arrives and is ringing |
| `CallStateChanged` | `call_path: s`, `old_state: i`, `new_state: i` | Fired on every ModemManager state transition |
| `CallEnded` | `call_path: s`, `number: s`, `disposition: s` | Fired when a call finishes; disposition is `answered`, `missed`, or `declined` |
| `IncomingSms` | `number: s`, `text: s`, `message_id: x` | Fired when an SMS is received and stored |
| `ModemAdded` | `modem_path: s` | Fired when a new modem is detected |
| `ModemRemoved` | `modem_path: s` | Fired when a modem disappears |

Call state values for `CallStateChanged`: `0`=Unknown, `1`=Dialing, `2`=Ringing-out, `3`=Ringing-in, `4`=Active, `5`=Held, `6`=Waiting, `7`=Terminated.

### Voice call methods

#### `Dial(number: s) → call_path: s`
Initiates an outgoing call to `number` (E.164 format, e.g. `+447456610606`). Returns the ModemManager Call object path. The call is recorded immediately as `outgoing`/`ongoing`.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone Dial s "+447456610606"
```

#### `AnswerCall(call_path: s)`
Answers a ringing incoming call. `call_path` is the ModemManager Call object path received in the `IncomingCall` signal.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone \
    AnswerCall s "/org/freedesktop/ModemManager1/Call/0"
```

#### `HangupCall(call_path: s)`
Hangs up or declines any call (incoming or outgoing).

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone \
    HangupCall s "/org/freedesktop/ModemManager1/Call/0"
```

### SMS methods

#### `SendSms(number: s, text: s) → message_id: x`
Sends an SMS to `number`. Returns the database ID of the stored outgoing record.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone \
    SendSms ss "+447456610606" "Hello from phone-service"
```

#### `MarkSmsRead(message_id: x)`
Marks an SMS record as read (clears the unread flag).

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone MarkSmsRead x 2
```

### History methods

#### `GetCallHistory(limit: u) → json: s`
Returns a JSON array of call records, newest first. Pass `0` for all records.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone GetCallHistory u 0
```

Each record:
```json
{
  "id": 1,
  "number": "+447456610606",
  "direction": "outgoing",
  "disposition": "answered",
  "started_at": "2026-03-11T14:36:38.027108655+00:00",
  "ended_at": "2026-03-11T14:38:12.000000000+00:00",
  "duration_seconds": 94
}
```

#### `GetSmsHistory(limit: u) → json: s`
Returns a JSON array of SMS records, newest first. Pass `0` for all records.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone GetSmsHistory u 0
```

Each record:
```json
{
  "id": 2,
  "number": "+447456610606",
  "text": "Yes I got it!",
  "direction": "incoming",
  "is_read": false,
  "sent_at": "2026-03-11T14:36:52.385018356+00:00",
  "modem_path": "/org/freedesktop/ModemManager1/Modem/594"
}
```

#### `DeleteCallRecord(record_id: x)`
Deletes a single call record by its database ID.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone DeleteCallRecord x 1
```

#### `DeleteSmsRecord(message_id: x)`
Deletes a single SMS record by its database ID.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone DeleteSmsRecord x 2
```

#### `ClearCallHistory()`
Deletes all call records.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone ClearCallHistory
```

### Modem control methods

#### `GetModems() → json: s`
Returns a JSON array of all detected modems.

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone GetModems
```

Example output:
```json
[{
  "path": "/org/freedesktop/ModemManager1/Modem/594",
  "manufacturer": "quectel",
  "model": "RM520N-GL",
  "equipment_id": "016508005941681",
  "state": 11
}]
```

ModemManager state values: `0`=Failed, `3`=Disabled, `4`=Disabling, `5`=Enabling, `6`=Enabled, `8`=Searching, `9`=Registered, `11`=Connected.

#### `EnableModem(modem_path: s)`
Enables a modem (forwarded to ModemManager).

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone \
    EnableModem s "/org/freedesktop/ModemManager1/Modem/594"
```

#### `DisableModem(modem_path: s)`
Disables a modem (forwarded to ModemManager).

```bash
busctl call fyi.ordner.Phone /fyi/ordner/Phone fyi.ordner.Phone \
    DisableModem s "/org/freedesktop/ModemManager1/Modem/594"
```

---

## Monitoring signals

To watch all signals from the service in real time (requires root):

```bash
sudo busctl monitor fyi.ordner.Phone
```

---

## Integrating with other software

Any application that can speak D-Bus can use this service. The system bus is accessible to all users on the machine. Typical integration patterns:

**Listen for incoming calls:**
Subscribe to the `IncomingCall` signal on `fyi.ordner.Phone` and call `AnswerCall` or `HangupCall` in response.

**Build a dialler UI:**
Call `Dial` to initiate, subscribe to `CallStateChanged` to track state, call `HangupCall` to end. Poll `GetCallHistory` or subscribe to `CallEnded` to update the call log.

**Build a messaging UI:**
Subscribe to `IncomingSms` for real-time delivery. Call `GetSmsHistory` to populate the conversation view. Call `SendSms` to send. Call `MarkSmsRead` when the user views a message.

---

## File layout

```
/usr/local/bin/phone-service          binary
/etc/systemd/system/phone-service.service
/usr/share/dbus-1/system.d/fyi.ordner.Phone.conf
/var/lib/phone-service/phone.db       SQLite history database
```

## Logs

```bash
journalctl -fu phone-service
journalctl -u phone-service --since today
```

Set `RUST_LOG=phone_service=debug` in the service environment for verbose output.
