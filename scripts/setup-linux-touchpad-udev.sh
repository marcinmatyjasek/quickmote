#!/usr/bin/env bash
# Install a udev uaccess rule granting the active local desktop session immediate
# access to /dev/uinput and physical touchpads (never keyboards) for Quickmote's
# Linux-to-macOS 3/4-finger trackpad gesture isolation on Wayland.
#
# Must be numbered between 60-input-id.rules (sets ID_INPUT_TOUCHPAD=1) and
# 73-seat-late.rules (executes RUN{builtin}+="uaccess" to apply the POSIX ACL).
#
# Usage:
#   sudo ./scripts/setup-linux-touchpad-udev.sh

set -euo pipefail

RULES_PATH="/etc/udev/rules.d/70-quickmote-touchpad.rules"
LEGACY_RULES_PATH="/etc/udev/rules.d/99-quickmote-touchpad.rules"

if [[ "${EUID}" -ne 0 ]]; then
  echo "Error: run this script with sudo: sudo $0" >&2
  exit 1
fi

rm -f "${LEGACY_RULES_PATH}"

cat > "${RULES_PATH}" <<'EOF'
# Quickmote: allow the active local console user (systemd-logind uaccess) to
# access /dev/uinput and physical touchpads (excluding keyboards) so 3/4-finger
# gestures are isolated from GNOME/Wayland without logging out or joining the
# broad input group. Must run after 60-input-id.rules and before 73-seat-late.rules.
KERNEL=="uinput", MODE="0660", TAG+="uaccess"
SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_TOUCHPAD}=="1", TAG+="uaccess"
EOF

chmod 0644 "${RULES_PATH}"

udevadm control --reload-rules
udevadm trigger --subsystem-match=input --action=change
udevadm trigger --name-match=uinput --action=change || true
udevadm settle --timeout=5 || true

echo "Installed ${RULES_PATH} and applied udev uaccess ACLs."

found_touchpad=0
for dev in /dev/input/event*; do
  [[ -e "${dev}" ]] || continue
  if udevadm info -q property -n "${dev}" 2>/dev/null | grep -q '^ID_INPUT_TOUCHPAD=1$'; then
    found_touchpad=1
    echo "Touchpad device: ${dev}"
    if command -v getfacl >/dev/null 2>&1; then
      getfacl -p "${dev}" 2>/dev/null | grep -E '^(# file:|user:|group:)' || true
    else
      ls -la "${dev}"
    fi
  fi
done

if [[ "${found_touchpad}" -eq 0 ]]; then
  echo "Note: no physical touchpad (ID_INPUT_TOUCHPAD=1) is currently attached."
fi

echo "Reconnect your Quickmote viewer window (no logout or reboot required)."
