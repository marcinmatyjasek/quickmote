# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

Use the macOS or Ubuntu app to pair computers, manage permissions and control a remote desktop. Sessions support keyboard and pointer input, trackpad gestures, text clipboard sync and automatic reconnect. Both apps support English and Polish.

See the [benchmark results](docs/benchmarks.md) for measured performance and test limits.

## Prerequisites

- **Rust toolchain (edition 2021):** `rustc`, `cargo`, `rustfmt`, and `clippy`.
- **FFmpeg (`ffmpeg`):** Required for live H.264 encode/decode benchmarks in `quickmote-m1-bench` and `quickmote-m2`.
- **Swift toolchain (macOS 13+):** `swift` for building and testing `apps/macos-viewer`.
- **Python 3 (`python3`):** Required for the Linux GTK4 viewer (`apps/linux-viewer`, with `python3-gi`, `gir1.2-gtk-4.0` and `librsvg2-common` on Ubuntu) and optional latency helper scripts (`scripts/click-latency-target.py`).
- **Tailscale:** Installed and logged into your tailnet for live peer path detection and Tailscale QUIC sessions.
- **Proofly CLI (optional):** `proofly` for running the local verification Gate configured in `proofly.config.json`.
- **Linux/Ubuntu host utilities:** `vainfo`, `lspci`, `nvidia-smi` (NVIDIA hosts), PipeWire, and `gstreamer1.0-tools` / `gstreamer1.0-pipewire`.

## Commands

### Linux and macOS desktop apps

On Linux, run `python3 apps/linux-viewer/quickmote_linux_app.py` or install the launcher with `scripts/install-linux-desktop.sh`. Install `python3-qrcode` for local QR display on Ubuntu. The code and copyable pairing link work without it. To isolate 3/4-finger trackpad gestures from GNOME Wayland without logging out or joining the `input` group, run `sudo ./scripts/setup-linux-touchpad-udev.sh` once (grants `uaccess` only to `/dev/uinput` and physical touchpads, never keyboards).

On the host, open **Pairing code** under **This computer**. This turns on incoming access. On the other computer, choose **Add Device → Pair with Code**. Use **Manual** for an existing trusted device. The device menu (**…**) contains permissions and revocation. Session controls live in the title bar. In Linux full screen, use Ctrl+Alt+Shift+F to return to the window and Ctrl+Alt+Shift+S to toggle diagnostics.

```sh
scripts/build-macos-app.sh
open dist/Quickmote.app
```

The build signs the app and its helpers locally with the only valid Apple Development identity when exactly one is available. To choose a certificate explicitly, set `QUICKMOTE_CODESIGN_IDENTITY` to its signing identity. Reuse the same identity for subsequent builds. Without a unique identity, a fresh build uses ad-hoc signing and warns that macOS may forget privacy grants after updates. Set the value to `-` for an explicit ad-hoc build. Use `QUICKMOTE_DIST_DIR` to stage a separate build while the current app is running.

After changing signing identity, open **System Settings → Privacy & Security → Accessibility**. If an old Quickmote entry is already enabled and the running app still lacks access, remove that entry and add the running copy using **Show app in Finder**. Only enable Input Monitoring if the viewer reports it is missing. Return to Quickmote to retry. Diagnostics (Control+Option+D) distinguish native multitouch from translated shortcuts and show the Mac filter status. On hosts without native touchpad support, a three- or four-finger horizontal swipe switches GNOME workspaces and a vertical swipe toggles the overview.

### Check host capabilities and capture

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### Test streaming and latency

```sh
# Local QUIC loopback, click latency and network impairment benchmarks
cargo run -p quickmote-m2 -- loopback-bench --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run --release -p quickmote-m2 -- click-latency-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json
cargo run --release -p quickmote-m2 -- m4-matrix-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json

# Replay 360 synthetic motion frames over local QUIC with 25 ms RTT, 40 Mbps and a 16-packet queue
cargo run --release -p quickmote-transport --example motion_link -- 40 16 360

# Simulate 8 ms RTT and drop two fragments every tenth frame to time selective recovery
cargo run --release -p quickmote-transport --example motion_link -- 80 128 360 8 1

# RustDesk comparison template, Python helper self-test & head-to-head evaluator
cargo run -p quickmote-m2 -- compare-rustdesk --template
python3 scripts/rustdesk-latency-bench.py --self-test
cargo run -p quickmote-m2 -- compare-rustdesk --quickmote qm.json --rustdesk rd.json --json

# Build, test, and self-test the native macOS SwiftUI viewer & ScreenCaptureKit helper + Linux GTK4 viewer
(cd apps/macos-viewer && swift test && swift build && .build/debug/QuickmoteViewer --self-test && .build/debug/QuickmoteMacCapture --self-test)
python3 apps/linux-viewer/quickmote_linux_viewer.py --self-test
```

### Manage devices and connect

Replace placeholders with your own Tailscale addresses and the fingerprint printed by the host. Use the paired device name for subsequent connections.

```sh
# Verify the host and session lifecycle
cargo run --release -p quickmote-m2 -- verify-macos --text
cargo run --release -p quickmote-m2 -- verify-mvp --width 2560 --height 1440 --fps 60 --clicks 8 --pace-realtime --json
cargo run --release -p quickmote-m2 -- pair --name ubuntu-desktop --addr <ip>:4433 --text
cargo run --release -p quickmote-m2 -- devices --json
cargo run --release -p quickmote-m2 -- connect ubuntu-desktop --reconnect-window-secs 120 --json
cargo run --release -p quickmote-m2 -- status --json && cargo run --release -p quickmote-m2 -- diagnostics --json

# Stream & control Mac host from Ubuntu over Tailscale
cargo run --release -p quickmote-m2 -- host --bind <mac-tailscale-ip>:4433 --source macos --input macos --encoder videotoolbox --width 2560 --height 1440 --fps 60
cargo run --release -p quickmote-m2 -- client --connect <mac-tailscale-ip>:4433 --fingerprint <sha256-hex> --render linux-window --input-mode auto-translate --lang pl

# Stream & control Ubuntu host from Mac over Tailscale
cargo run -p quickmote-m2 -- host --bind <ubuntu-tailscale-ip>:4433 --source wayland --unattended --input auto --encoder auto
cargo run -p quickmote-m2 -- client --connect <ubuntu-tailscale-ip>:4433 --fingerprint <sha256-hex> --render macos-window --input-mode auto-translate --lang pl

# Live click-to-display benchmark (run click-latency-target.py on Ubuntu, then benchmark from Mac)
python3 scripts/click-latency-target.py
cargo run -p quickmote-m2 -- click-latency-bench --connect <ubuntu-tailscale-ip>:4433 --fingerprint <sha256-hex> --clicks 20 --json
```

### Local Verification

Run the primary local Gate with Proofly (or the underlying Cargo commands directly):

```sh
proofly run
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```
