#!/usr/bin/env bash
# Install Quickmote's native Linux GTK4 desktop application launcher (.desktop).
#
# Builds the release `quickmote-cli` binary (unless `--skip-build` is passed) and
# installs an XDG desktop entry under `${XDG_DATA_HOME:-$HOME/.local/share}/applications/quickmote.desktop`.

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "$0")/.." && pwd)"
APP_SCRIPT="${REPO_ROOT}/apps/linux-viewer/quickmote_linux_app.py"
SKIP_BUILD=0

usage() {
  cat <<'EOF'
Usage: install-linux-desktop.sh [OPTIONS]

Build the release quickmote-cli binary and install the Quickmote XDG .desktop launcher.

Options:
  --skip-build   Skip `cargo build --release -p quickmote-cli`
  -h, --help     Show this help message and exit
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unrecognized argument '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

if [[ ! -f "${APP_SCRIPT}" ]]; then
  echo "Error: Quickmote Linux app script not found at ${APP_SCRIPT}" >&2
  exit 1
fi

if [[ "${SKIP_BUILD}" -eq 0 ]]; then
  if ! command -v cargo >/dev/null 2>&1; then
    echo "Error: cargo not found in PATH. Install Rust or pass --skip-build if quickmote-cli is already built." >&2
    exit 1
  fi
  echo "Building quickmote-cli (--release)..."
  (cd "${REPO_ROOT}" && cargo build --release -p quickmote-cli)
fi

XDG_APPS_DIR="${XDG_DATA_HOME:-${HOME}/.local/share}/applications"
DESKTOP_FILE="${XDG_APPS_DIR}/quickmote.desktop"
mkdir -p "${XDG_APPS_DIR}"

cat > "${DESKTOP_FILE}" <<EOF
[Desktop Entry]
Type=Application
Version=1.0
Name=Quickmote
GenericName=Remote Desktop
Comment=Low-latency remote desktop over Tailscale
Exec=python3 "${APP_SCRIPT}"
Path=${REPO_ROOT}
Icon=${REPO_ROOT}/apps/desktop/Artwork/Quickmote.svg
Terminal=false
Categories=Network;RemoteAccess;Utility;
StartupNotify=true
StartupWMClass=dev.quickmote.DesktopApp
EOF

chmod 0644 "${DESKTOP_FILE}"

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database "${XDG_APPS_DIR}" >/dev/null 2>&1 || true
fi

echo "Installed Quickmote desktop launcher: ${DESKTOP_FILE}"
echo "Launch from your application menu or run:"
echo "  python3 \"${APP_SCRIPT}\""
echo "To isolate 3/4-finger Linux trackpad gestures on Wayland immediately (no logout required):"
echo "  sudo \"${REPO_ROOT}/scripts/setup-linux-touchpad-udev.sh\""
