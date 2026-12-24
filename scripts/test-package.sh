#!/usr/bin/env bash
# Exercise the packaged files outside the source tree.
set -euo pipefail
artifact="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
cd "$work"
case "$artifact" in
  *.deb)
    dpkg-deb -x "$artifact" .
    dpkg-deb -f "$artifact" Depends | grep -q gir1.2-gtk-4.0
    dpkg-deb -f "$artifact" Depends | grep -qw pkexec
    dpkg-deb -f "$artifact" Depends | grep -qw ca-certificates
    grep -q '^Exec=/usr/bin/quickmote$' usr/share/applications/quickmote.desktop
    test -e usr/share/quickmote/desktop/Artwork/Quickmote.svg
    test -x usr/bin/quickmote-cli
    cli_version="$(usr/bin/quickmote-cli --version | awk '{print $2}')"
    deb_version="$(dpkg-deb -f "$artifact" Version)"
    test -n "$cli_version" && test "$deb_version" = "$cli_version"
    dpkg-deb -f "$artifact" Maintainer | grep -vq '\.invalid'
    usr/bin/quickmote --self-test
    PYTHONPATH=usr/share/quickmote/linux-viewer /usr/bin/python3 -B - <<'PYTHON'
from types import SimpleNamespace
from app_core import format_app_touchpad_status
from viewer_core import format_touchpad_gesture_status
status = SimpleNamespace(mode="permission-denied")
for lang, expected in (("en", "Optional"), ("pl", "Opcjonalne")):
    for text in (format_app_touchpad_status(lang, status), format_touchpad_gesture_status(status, lang)):
        assert "sudo" not in text and expected in text, text
PYTHON
    /usr/bin/python3 usr/share/quickmote/linux-viewer/quickmote_linux_viewer.py --self-test
    ;;
  *.dmg)
    hdiutil attach -nobrowse -readonly -mountpoint "$work/image" "$artifact"
    trap 'hdiutil detach "$work/image" && rm -rf "$work"' EXIT
    test -L image/Applications
    codesign --verify --deep --strict image/Quickmote.app
    image/Quickmote.app/Contents/MacOS/Quickmote --self-test
    cli_version="$(image/Quickmote.app/Contents/MacOS/quickmote-cli --version | awk '{print $2}')"
    plist_version="$(plutil -extract CFBundleShortVersionString raw image/Quickmote.app/Contents/Info.plist)"
    test -n "$cli_version" && test "$plist_version" = "$cli_version"
    ;;
  *) exit 2 ;;
esac
if [[ -n "${QUICKMOTE_EXPECTED_VERSION:-}" && "$cli_version" != "$QUICKMOTE_EXPECTED_VERSION" ]]; then
    echo "Expected Quickmote $QUICKMOTE_EXPECTED_VERSION, found $cli_version" >&2
    exit 1
fi
