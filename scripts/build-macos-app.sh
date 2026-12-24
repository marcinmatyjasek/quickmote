#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"
SWIFT_PKG_DIR="${REPO_ROOT}/apps/macos-viewer"
DIST_DIR="${QUICKMOTE_DIST_DIR:-${REPO_ROOT}/dist}"
mkdir -p "${DIST_DIR}"
STAGING_DIR="$(mktemp -d "${DIST_DIR}/.quickmote-build.XXXXXXXX")"
cleanup_build() {
    if [[ -d "${STAGING_DIR}/previous.app" && ! -e "${DIST_DIR}/Quickmote.app" ]]; then
        mv "${STAGING_DIR}/previous.app" "${DIST_DIR}/Quickmote.app" || return 1
    fi
    rm -rf "${STAGING_DIR}"
}
trap cleanup_build EXIT
APP_BUNDLE="${STAGING_DIR}/Quickmote.app"
CONTENTS_DIR="${APP_BUNDLE}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"

echo "==> Building release Rust CLI (quickmote-cli)..."
(cd "${REPO_ROOT}" && cargo build --locked --release -p quickmote-cli)

echo "==> Building release Swift macOS targets (Quickmote, QuickmoteViewer, QuickmoteMacCapture)..."
(
    cd "${SWIFT_PKG_DIR}"
    swift build -c release --product Quickmote
    swift build -c release --product QuickmoteViewer
    swift build -c release --product QuickmoteMacCapture
)

SWIFT_BIN_DIR="$(cd "${SWIFT_PKG_DIR}" && swift build -c release --show-bin-path)"
RUST_CLI_BIN="${REPO_ROOT}/target/release/quickmote-cli"

for required_bin in \
    "${RUST_CLI_BIN}" \
    "${SWIFT_BIN_DIR}/Quickmote" \
    "${SWIFT_BIN_DIR}/QuickmoteViewer" \
    "${SWIFT_BIN_DIR}/QuickmoteMacCapture"; do
    if [[ ! -x "${required_bin}" ]]; then
        echo "Error: expected executable not found: ${required_bin}" >&2
        exit 1
    fi
done

echo "==> Assembling Quickmote.app..."
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"

cp -R "${SWIFT_BIN_DIR}/QuickmoteDesktop_QuickmoteDesktop.bundle" "${RESOURCES_DIR}/"
cp "${SWIFT_BIN_DIR}/Quickmote" "${MACOS_DIR}/Quickmote"
cp "${RUST_CLI_BIN}" "${MACOS_DIR}/quickmote-cli"
cp "${SWIFT_BIN_DIR}/QuickmoteViewer" "${MACOS_DIR}/QuickmoteViewer"
cp "${SWIFT_BIN_DIR}/QuickmoteMacCapture" "${MACOS_DIR}/QuickmoteMacCapture"
chmod +x \
    "${MACOS_DIR}/Quickmote" \
    "${MACOS_DIR}/quickmote-cli" \
    "${MACOS_DIR}/QuickmoteViewer" \
    "${MACOS_DIR}/QuickmoteMacCapture"

ICON_PLIST_ENTRY=""
generate_app_icon() {
    if ! command -v iconutil >/dev/null 2>&1 || ! command -v swift >/dev/null 2>&1; then
        return 1
    fi
    local tmp_dir
    tmp_dir="$(mktemp -d)"
    local iconset_dir="${tmp_dir}/AppIcon.iconset"
    mkdir -p "${iconset_dir}"

    swift - "${iconset_dir}" "${REPO_ROOT}/apps/desktop/Artwork/Quickmote.svg" <<'SWIFT_EOF'
import AppKit
import Foundation

guard let logo = NSImage(contentsOfFile: CommandLine.arguments[2]) else { exit(1) }
let outDir = CommandLine.arguments[1]

func renderIcon(px: Int, filename: String) throws {
    let size = NSSize(width: px, height: px)
    let image = NSImage(size: size)
    image.lockFocus()

    let rect = NSRect(origin: .zero, size: size)
    logo.draw(in: rect.insetBy(dx: CGFloat(px) * 0.06, dy: CGFloat(px) * 0.06))
    image.unlockFocus()

    guard let tiff = image.tiffRepresentation,
          let rep = NSBitmapImageRep(data: tiff),
          let png = rep.representation(using: .png, properties: [:])
    else {
        exit(1)
    }
    let url = URL(fileURLWithPath: outDir).appendingPathComponent(filename)
    try png.write(to: url)
}

let specs: [(Int, String)] = [
    (16, "icon_16x16.png"),
    (32, "icon_16x16@2x.png"),
    (32, "icon_32x32.png"),
    (64, "icon_32x32@2x.png"),
    (128, "icon_128x128.png"),
    (256, "icon_128x128@2x.png"),
    (256, "icon_256x256.png"),
    (512, "icon_256x256@2x.png"),
    (512, "icon_512x512.png"),
    (1024, "icon_512x512@2x.png"),
]

do {
    for (px, name) in specs {
        try renderIcon(px: px, filename: name)
    }
} catch {
    exit(1)
}
SWIFT_EOF

    iconutil -c icns "${iconset_dir}" -o "${RESOURCES_DIR}/AppIcon.icns"
    rm -rf "${tmp_dir}"
}

if generate_app_icon >/dev/null 2>&1; then
    ICON_PLIST_ENTRY="    <key>CFBundleIconFile</key>
    <string>AppIcon</string>"
    echo "==> Generated AppIcon.icns"
else
    echo "==> Skipping optional .icns generation (continuing without custom icon)"
fi

APP_VERSION="$(awk -F '"' '/^version =/ {print $2; exit}' "${REPO_ROOT}/Cargo.toml")"
if [[ -z "${APP_VERSION}" ]]; then
    echo "Error: could not read workspace version from Cargo.toml" >&2
    exit 1
fi
APP_BUILD_NUMBER="${QUICKMOTE_BUILD_NUMBER:-1}"

cat > "${CONTENTS_DIR}/Info.plist" <<PLIST_EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleDevelopmentRegion</key>
    <string>en</string>
    <key>CFBundleDisplayName</key>
    <string>Quickmote</string>
    <key>CFBundleExecutable</key>
    <string>Quickmote</string>
    <key>CFBundleIdentifier</key>
    <string>io.quickmote.app</string>
    <key>CFBundleInfoDictionaryVersion</key>
    <string>6.0</string>
    <key>CFBundleName</key>
    <string>Quickmote</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>${APP_VERSION}</string>
    <key>CFBundleVersion</key>
    <string>${APP_BUILD_NUMBER}</string>
${ICON_PLIST_ENTRY}
    <key>LSMinimumSystemVersion</key>
    <string>13.0</string>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSPrincipalClass</key>
    <string>NSApplication</string>
    <key>NSScreenCaptureUsageDescription</key>
    <string>Quickmote needs Screen Recording access to share your macOS display when accepting incoming remote desktop connections.</string>
    <key>NSAccessibilityUsageDescription</key>
    <string>Quickmote needs Accessibility access to block local macOS trackpad gestures during remote Linux sessions and inject input when hosting macOS.</string>
    <key>NSInputMonitoringUsageDescription</key>
    <string>Quickmote uses Input Monitoring to intercept multi-finger trackpad gestures at the HID level so they only act on the remote computer.</string>
</dict>
</plist>
PLIST_EOF

echo -n "APPL????" > "${CONTENTS_DIR}/PkgInfo"

identity="${QUICKMOTE_CODESIGN_IDENTITY:-}"
if [[ -z "${identity}" ]]; then
    # A stable designated requirement lets macOS recognize subsequent local builds.
    # Never choose arbitrarily between different developers or teams.
    identity="$(/usr/bin/security find-identity -v -p codesigning | awk '
        /"Apple Development:/ && length($2) == 40 { identities[$2] = 1 }
        END { for (id in identities) { count++; selected = id }
              if (count == 1) print selected }
    ')"
    if [[ -z "${identity}" ]]; then
        if [[ -d "${DIST_DIR}/Quickmote.app" ]] && codesign -dv "${DIST_DIR}/Quickmote.app" 2>&1 | grep -q '^TeamIdentifier=[A-Z0-9]'; then
            echo "Cannot select a unique Apple Development identity. Set QUICKMOTE_CODESIGN_IDENTITY to preserve the installed app's signature." >&2
            exit 1
        fi
        identity="-"
    fi
fi
if [[ "${identity}" == "-" ]]; then
    echo "Warning: ad-hoc builds can lose macOS privacy permissions after each rebuild. Set QUICKMOTE_CODESIGN_IDENTITY to a development certificate." >&2
else
    echo "==> Signing Quickmote and its helpers with a local code signing identity..."
fi

sign_component() {
    if [[ "$identity" == "Developer ID Application:"* ]]; then
        codesign --force --options runtime --timestamp --sign "$identity" -i "$1" "$2"
    else
        codesign --force --timestamp=none --sign "$identity" -i "$1" "$2"
    fi
}
sign_component "io.quickmote.app.cli" "${MACOS_DIR}/quickmote-cli"
sign_component "io.quickmote.app.viewer" "${MACOS_DIR}/QuickmoteViewer"
sign_component "io.quickmote.app.capture" "${MACOS_DIR}/QuickmoteMacCapture"
sign_component "io.quickmote.app" "${APP_BUNDLE}"
codesign --verify --deep --strict "${APP_BUNDLE}"

# Keep the previous bundle intact if building, signing or verification fails.
if [[ -e "${DIST_DIR}/Quickmote.app" ]]; then
    mv "${DIST_DIR}/Quickmote.app" "${STAGING_DIR}/previous.app"
fi
mv "${APP_BUNDLE}" "${DIST_DIR}/Quickmote.app"
echo ""
echo "Built macOS desktop bundle: ${DIST_DIR}/Quickmote.app"
echo "Launch with:"
printf '  open %q\n' "${DIST_DIR}/Quickmote.app"
