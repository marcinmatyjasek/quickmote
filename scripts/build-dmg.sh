#!/usr/bin/env bash
# Build in isolation, leaving the running app and any previous image intact on failure.
set -euo pipefail
cd "$(dirname "$0")/.."
dest="${QUICKMOTE_DIST_DIR:-$PWD/dist}"
profile="${QUICKMOTE_NOTARY_PROFILE:-}"
case "${1:-}" in
    --release)
        if [[ -z "$profile" ]]; then
            echo "Set QUICKMOTE_NOTARY_PROFILE for notarization." >&2
            exit 1
        fi
        if [[ "${QUICKMOTE_CODESIGN_IDENTITY:-}" != "Developer ID Application:"* ]]; then
            echo "Notarization requires an explicit Developer ID Application identity." >&2
            exit 1
        fi
        dest="$dest/release"
        ;;
    "")
        if [[ -n "$profile" ]]; then
            echo "Use --release to submit a disk image to Apple or unset QUICKMOTE_NOTARY_PROFILE." >&2
            exit 1
        fi
        ;;
    *) echo "Usage: scripts/build-dmg.sh [--release]" >&2; exit 2 ;;
esac
mkdir -p "$dest"
work="$(mktemp -d "$dest/.image.XXXXXXXX")"
trap 'rm -rf "$work"' EXIT
QUICKMOTE_DIST_DIR="$work/root" scripts/build-macos-app.sh
ln -s /Applications "$work/root/Applications"
hdiutil create -quiet -volname Quickmote -srcfolder "$work/root" -format UDZO "$work/Quickmote.dmg"
if [[ -n "$profile" ]]; then
    codesign --timestamp --sign "$QUICKMOTE_CODESIGN_IDENTITY" "$work/Quickmote.dmg"
    codesign --verify --strict "$work/Quickmote.dmg"
    xcrun notarytool submit "$work/Quickmote.dmg" --keychain-profile "$profile" --wait --output-format plist > "$work/result.plist"
    if [[ "$(plutil -extract status raw "$work/result.plist")" != "Accepted" ]]; then
        echo "Apple did not accept the image. Check the submission in notarytool history." >&2
        exit 1
    fi
    xcrun stapler staple "$work/Quickmote.dmg"
    xcrun stapler validate "$work/Quickmote.dmg"
    spctl --assess --type open --context context:primary-signature "$work/Quickmote.dmg"
    spctl --assess --type execute "$work/root/Quickmote.app"
else
    echo "Local test image only. No notarization was requested." >&2
fi
hdiutil verify -quiet "$work/Quickmote.dmg"
mv "$work/Quickmote.dmg" "$dest/Quickmote.dmg"
