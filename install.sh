#!/usr/bin/env bash
# install.sh — build and install the phone-service system DBUS service.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"

BINARY_NAME="phone-service"
INSTALL_BIN="/usr/local/bin/${BINARY_NAME}"
SYSTEMD_UNIT="${SCRIPT_DIR}/systemd/phone-service.service"
SYSTEMD_DEST="/etc/systemd/system/phone-service.service"
DBUS_CONF="${SCRIPT_DIR}/dbus/fyi.ordner.Phone.conf"
DBUS_CONF_DEST="/usr/share/dbus-1/system.d/fyi.ordner.Phone.conf"
STATE_DIR="/var/lib/phone-service"

# ── Colour helpers ────────────────────────────────────────────────────────────
GREEN='\033[0;32m'; YELLOW='\033[1;33m'; RED='\033[0;31m'; NC='\033[0m'
info()  { echo -e "${GREEN}[INFO]${NC}  $*"; }
warn()  { echo -e "${YELLOW}[WARN]${NC}  $*"; }
error() { echo -e "${RED}[ERROR]${NC} $*" >&2; }

# ── Root check ────────────────────────────────────────────────────────────────
if [[ "${EUID}" -ne 0 ]]; then
    error "This script must be run as root (sudo $0)."
    exit 1
fi

# ── 1. Build the release binary ───────────────────────────────────────────────
info "Building ${BINARY_NAME} (release)…"
cd "${SCRIPT_DIR}"
sudo -u "${SUDO_USER:-root}" cargo build --release 2>&1
BUILT_BINARY="${SCRIPT_DIR}/target/release/${BINARY_NAME}"

if [[ ! -f "${BUILT_BINARY}" ]]; then
    error "Build failed — binary not found at ${BUILT_BINARY}"
    exit 1
fi
info "Build succeeded: ${BUILT_BINARY}"

# ── 2. Install binary ─────────────────────────────────────────────────────────
info "Installing binary to ${INSTALL_BIN}…"
install -o root -g root -m 0755 "${BUILT_BINARY}" "${INSTALL_BIN}"

# ── 3. Install systemd unit ───────────────────────────────────────────────────
info "Installing systemd unit to ${SYSTEMD_DEST}…"
install -o root -g root -m 0644 "${SYSTEMD_UNIT}" "${SYSTEMD_DEST}"

# ── 4. Install DBUS policy ────────────────────────────────────────────────────
info "Installing DBUS policy to ${DBUS_CONF_DEST}…"
install -o root -g root -m 0644 "${DBUS_CONF}" "${DBUS_CONF_DEST}"

# ── 5. Create state directory ─────────────────────────────────────────────────
info "Creating state directory ${STATE_DIR}…"
install -d -o root -g root -m 0750 "${STATE_DIR}"

# ── 6. Reload systemd ────────────────────────────────────────────────────────
info "Reloading systemd daemon…"
systemctl daemon-reload

# ── 7. Enable and start the service ──────────────────────────────────────────
info "Enabling phone-service…"
systemctl enable phone-service.service

info "Starting phone-service…"
systemctl restart phone-service.service

# ── 8. Report status ─────────────────────────────────────────────────────────
sleep 1
if systemctl is-active --quiet phone-service.service; then
    info "phone-service is running."
else
    warn "phone-service may not have started correctly.  Check: journalctl -u phone-service -n 50"
fi

echo ""
info "Installation complete."
info "  Logs:   journalctl -fu phone-service"
info "  Status: systemctl status phone-service"
