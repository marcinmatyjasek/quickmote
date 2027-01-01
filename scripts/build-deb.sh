#!/usr/bin/env bash
# Build natively on the target Debian architecture. No installation or service changes.
set -euo pipefail
cd "$(dirname "$0")/.."
cargo build --locked --release -p quickmote-cli
arch="$(dpkg --print-architecture)"
stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT
base="$stage/usr/share/quickmote"
mkdir -p "$stage"/{DEBIAN,usr/bin,usr/share/applications,usr/share/icons/hicolor/scalable/apps} \
    "$base"/{linux-viewer,desktop/Artwork} dist
install -m755 target/release/quickmote-cli "$stage/usr/bin/"

# Weston loads modules into its own process. Build one per installed SDK and
# resolve its symbols from the running compositor, never a second libweston.
if command -v pkg-config >/dev/null; then
    while read -r sdk; do
        cflags="$(pkg-config --cflags "$sdk")"
        read -r -a flags <<< "$cflags"
        mkdir -p "$stage/usr/lib/quickmote"
        cc -shared -fPIC -O2 "${flags[@]}" crates/quickmote-capture/src/weston_local_cursor.c \
            -o "$stage/usr/lib/quickmote/local-cursor-${sdk#libweston-}.so"
    done < <(pkg-config --list-all | awk '$1 ~ /^libweston-[0-9]+$/ {print $1}')
fi
install -m644 apps/linux-viewer/{app_core,evdev_touchpad,quickmote_linux_app,quickmote_linux_viewer,viewer_clipboard,viewer_core}.py \
    apps/linux-viewer/desktop.css "$base/linux-viewer/"
install -m644 apps/desktop/Artwork/* "$base/desktop/Artwork/"
install -m644 apps/desktop/Artwork/Quickmote.svg "$stage/usr/share/icons/hicolor/scalable/apps/quickmote.svg"
cat > "$stage/usr/bin/quickmote" <<'LAUNCH'
#!/bin/sh
set -eu
bin=$(dirname "$(readlink -f "$0")")
export QUICKMOTE_BIN="$bin/quickmote-cli"
exec /usr/bin/python3 -B "$bin/../share/quickmote/linux-viewer/quickmote_linux_app.py" "$@"
LAUNCH
chmod 755 "$stage/usr/bin/quickmote"
cat > "$stage/usr/share/applications/quickmote.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=Quickmote
Exec=/usr/bin/quickmote
Icon=quickmote
Terminal=false
Categories=Network;RemoteAccess;
StartupWMClass=dev.quickmote.DesktopApp
DESKTOP
version="$(awk -F '"' '/^version =/ {print $2; exit}' Cargo.toml)"
if [[ -z "$version" ]]; then
    echo "Error: could not read workspace version from Cargo.toml" >&2
    exit 1
fi
maintainer="${QUICKMOTE_DEB_MAINTAINER:-Marcin Matyjasek <33665352+marcinmatyjasek@users.noreply.github.com>}"
cat > "$stage/DEBIAN/control" <<EOF
Package: quickmote
Version: $version
Architecture: $arch
Maintainer: $maintainer
Homepage: https://github.com/marcinmatyjasek/quickmote
Description: Remote desktop for your computers over Tailscale
Depends: ca-certificates, pkexec, libc6 (>= 2.36), libgcc-s1, python3 (>= 3.10), python3-gi, gir1.2-gtk-4.0, librsvg2-common, python3-qrcode, gir1.2-gstreamer-1.0, gir1.2-gst-plugins-base-1.0, gstreamer1.0-tools, gstreamer1.0-pipewire, gstreamer1.0-plugins-base, gstreamer1.0-plugins-good, gstreamer1.0-plugins-bad, gstreamer1.0-plugins-ugly, gstreamer1.0-libav, ffmpeg, wl-clipboard, xdg-desktop-portal
Recommends: xvfb, weston, xwayland, libxtst6, dbus-daemon
Suggests: tailscale
EOF
chmod 755 "$stage" "$stage/DEBIAN"
dpkg-deb --root-owner-group --build "$stage" "dist/quickmote-$arch.deb"
