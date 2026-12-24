#!/usr/bin/env bash
# Local pre-push verification on Apple silicon macOS.
set -euo pipefail
cd "$(dirname "$0")/.."

build_dmg=false
case "${1:-}" in
    "") ;;
    --dmg) build_dmg=true ;;
    *) echo "Usage: $0 [--dmg]" >&2; exit 2 ;;
esac

if [[ "$(uname -s)" != "Darwin" || "$(uname -m)" != "arm64" ]]; then
    echo "scripts/verify-macos.sh must be run on Apple silicon macOS." >&2
    exit 1
fi

echo "==> Testing Swift, viewer, and capture helpers..."
(
    cd apps/macos-viewer
    swift test
    swift build
    .build/debug/QuickmoteViewer --self-test
    .build/debug/QuickmoteMacCapture --self-test
)

echo "==> Checking Rust formatting, lint, tests, and pairing..."
cargo fmt --all -- --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --release --workspace --locked -- --test-threads=1
cargo build --locked -p quickmote-cli
python3 -m unittest scripts.test_setup

if [[ "$build_dmg" == true ]]; then
    echo "==> Building and verifying an isolated test DMG..."
    version="$(awk -F '"' '/^version =/ {print $2; exit}' Cargo.toml)"
    work="$(mktemp -d)"
    trap 'rm -rf "$work"' EXIT
    QUICKMOTE_DIST_DIR="$work" \
        QUICKMOTE_CODESIGN_IDENTITY="${QUICKMOTE_CODESIGN_IDENTITY:--}" \
        scripts/build-dmg.sh
    QUICKMOTE_EXPECTED_VERSION="$version" \
        scripts/test-package.sh "$work/Quickmote.dmg"
fi

echo "MACOS_VERIFY_OK"
