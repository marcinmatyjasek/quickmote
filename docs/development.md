# Develop Quickmote

For package installation and pairing, see the [user guide](../README.md).

## Prerequisites for building

Install Rust 1.89 or later with Cargo. Run the build script from the repository root. To test the result, pass its path to `scripts/test-package.sh` on the same platform.

- **macOS** requires Swift 5.9 or later. Run `scripts/build-dmg.sh` to create `dist/Quickmote.dmg`.
- **Linux** requires `dpkg`. Build the amd64 package on Debian 12 to match the minimum glibc version. Run `scripts/build-deb.sh` to create `dist/quickmote-<architecture>.deb`.

### Run from source

- **Mac.** Run `scripts/build-macos-app.sh`, then `open dist/Quickmote.app`. Set `QUICKMOTE_DIST_DIR` to build separately while the app is running.
- **Signing.** The build uses a unique Apple Development identity when available. Set `QUICKMOTE_CODESIGN_IDENTITY` to reuse a specific identity. Ad hoc builds (`-`) may lose privacy grants. If access breaks after a signing change, use **Show app in Finder** to add the current app under **Accessibility**.
- **Linux.** Install `python3-gi`, `gir1.2-gtk-4.0`, `librsvg2-common`, and optionally `python3-qrcode`. Run `cargo build -p quickmote-cli`, then `python3 apps/linux-viewer/quickmote_linux_app.py`. The [desktop launcher](../scripts/install-linux-desktop.sh) depends on this checkout. See the [package dependencies](../scripts/build-deb.sh) for media and screen capture tools.
- **Trackpad gestures.** See the [viewer settings](../README.md#overview-of-access-and-permissions). On Mac, grant Input Monitoring only if requested. On GNOME Wayland, review the [optional udev rules](../scripts/setup-linux-touchpad-udev.sh) before running `sudo ./scripts/setup-linux-touchpad-udev.sh`. They grant the active user access to physical touchpads and `/dev/uinput`.

## Verify the installers

- **Linux** · Run `scripts/test-package.sh dist/quickmote-<architecture>.deb` to check the extracted package and launcher outside the source tree. Test capture, input, and clipboard separately on a real Wayland desktop. Quickmote opens the vendor's current Tailscale package on request. The standalone package does not configure an APT repository for future Tailscale updates.
- **Mac** · Leave `QUICKMOTE_NOTARY_PROFILE` unset for local builds and run `scripts/test-package.sh dist/Quickmote.dmg` to verify the mounted image, code signature, and self-test.

### Prepare a Mac release

1. Configure a [Developer ID Application certificate](https://developer.apple.com/help/account/certificates/developer-id-certificates/) and a [notarytool Keychain profile](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution).
2. Set `QUICKMOTE_CODESIGN_IDENTITY` to the full certificate name beginning with `Developer ID Application:` and `QUICKMOTE_NOTARY_PROFILE` to the profile name. Keep credentials out of the repository.
3. Run `scripts/build-dmg.sh --release` only when authorized to upload the image to Apple. The build signs the app and helpers with hardened runtime and timestamps, signs the image, waits for notarization, attaches and validates the ticket, and checks Gatekeeper acceptance.
4. Test `dist/release/Quickmote.dmg` on a separate Mac before distribution. Confirm first launch, permissions, and a real connection. The script does not publish the image.

## Commands

### Manage devices and connect

Run one command at a time. Choose the host command for your system and replace its IP placeholder with the host's Tailscale address. If the desktop app is already sharing, [pair in the app](../README.md#pair-your-computers) and skip to the viewer commands.

```sh
cargo run --release -p quickmote-cli -- host --serve --require-trust --bind <ubuntu-tailscale-ip>:4433 --source wayland --input auto --encoder auto
cargo run --release -p quickmote-cli -- host --serve --require-trust --bind <mac-tailscale-ip>:4433 --source macos --input macos --encoder videotoolbox
# In a second terminal on the Ubuntu host, generate a code for the Mac viewer.
cargo run --release -p quickmote-cli -- pair --name ubuntu-desktop --addr <ubuntu-tailscale-ip>:4433 --require-approval --text
# Enter the code in the Mac app and compare both screens. Run this on Ubuntu, type the code,
# and press Enter. Then select Pair and connect on the Mac.
cargo run --release -p quickmote-cli -- pair --approve-stdin
# After disconnecting, use the saved name listed on the Mac. On Ubuntu, use --render linux-window.
cargo run --release -p quickmote-cli -- devices --json
cargo run --release -p quickmote-cli -- connect ubuntu-desktop --render macos-window --input-mode auto-translate --reconnect-window-secs 120
cargo run --release -p quickmote-cli -- status --json && cargo run --release -p quickmote-cli -- diagnostics --json
```

### Run tests, capture checks, and benchmarks

Install FFmpeg for live codec benchmarks. On Apple silicon, run `./scripts/verify-macos.sh` before pushing (or `./scripts/verify-macos.sh --dmg` to also build and test an isolated DMG). For pairing tests, run `cargo build -p quickmote-cli` and `python3 -m unittest scripts.test_setup`. Set `QUICKMOTE_PREVIOUS_BIN` to an older binary to test both upgrade directions.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
(cd apps/macos-viewer && swift test && swift build && .build/debug/QuickmoteViewer --self-test && .build/debug/QuickmoteMacCapture --self-test)
python3 -m unittest discover -s apps/linux-viewer -p 'test_*.py'
python3 apps/linux-viewer/quickmote_linux_viewer.py --self-test
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
# Ubuntu desktop with PipeWire, GStreamer, and FFmpeg
cargo run -p quickmote-bench -- verify-ubuntu --json
# Mac with screen capture permission and VideoToolbox
cargo run --release -p quickmote-cli -- verify-macos --text
cargo run --release -p quickmote-cli -- verify-mvp --width 2560 --height 1440 --fps 60 --clicks 8 --pace-realtime --json
cargo run --release -p quickmote-cli -- loopback-bench --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run --release -p quickmote-cli -- click-latency-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json
cargo run --release -p quickmote-cli -- m4-matrix-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json
# Synthetic loopback only. Run the client in a second terminal with the printed fingerprint.
cargo run -p quickmote-cli -- host --bind 127.0.0.1:4433 --allow-loopback --source synthetic --input none --encoder fake --pace-realtime
cargo run -p quickmote-cli -- client --connect 127.0.0.1:4433 --allow-loopback --fingerprint <sha256-hex> --decoder fake --max-frames 30 --no-input
cargo run --release -p quickmote-transport --example motion_link -- 40 16 360
cargo run -p quickmote-cli -- compare-rustdesk --template
python3 scripts/rustdesk-latency-bench.py --self-test
```

See the [benchmark results and test limits](benchmarks.md). For live click latency, run [the target](../scripts/click-latency-target.py) on Ubuntu and use `click-latency-bench --connect` on the Mac.
