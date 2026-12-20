# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

- **Architecture:** Shared Rust core for signaling, media pipeline, and bidirectional input/session state over direct peer-to-peer QUIC ([Quinn](https://github.com/quinn-rs/quinn)) across your Tailscale tailnet.
- **Video & input pipeline:** Hardware-first H.264 encode/decode (VA-API / NVENC on Linux, VideoToolbox / `VTDecompressionSession` on macOS) with low-latency frame pacing, unreliable pointer datagrams (channel `1`), and priority-30 reliable input events.
- **Native UIs:** SwiftUI (macOS — M2/M3 viewer & M5 ScreenCaptureKit helper in `apps/macos-viewer`), GTK4 (Ubuntu/Linux — M5 viewer in `apps/linux-viewer`), and planned Kotlin/Compose (Android), with English and Polish localization.
- **Primary performance target (live RustDesk comparison `UNVERIFIED`):** Cut RustDesk's median click-to-display latency in half at comparable visual quality while meeting absolute `< 30 ms` P50 / `< 50 ms` P95 / `< 80 ms` P99 targets. Local M4 in-process VideoToolbox loopback achieves `17.538 ms` P50 (`10.4x` faster than M3's `182.416 ms` FFmpeg pipes); live cross-host Tailscale vs RustDesk remains `UNVERIFIED`.

## Current Status (Milestones M0–M6)

- **Milestone M0 — Feasibility baseline (`quickmote-probe`):** Read-only, zero-dependency Rust CLI probe (`crates/quickmote-probe`) classifying host capabilities and the 5-state host session matrix. See [docs/m0-feasibility.md](docs/m0-feasibility.md).
- **Milestone M1 — Capture & hardware-first H.264 encoding (`quickmote-media`, `quickmote-capture`, `quickmote-m1-bench`):** Hardware-first H.264 codec negotiation, Annex-B framing, Wayland Mutter/Portal ScreenCast capture with `0600` `restore_token` persistence, and 5-state Ubuntu verification (Scenarios 1–2 verified; 3–5 remain `UNVERIFIED`). See [docs/m1-capture-encode.md](docs/m1-capture-encode.md).
- **Milestone M2 — Ubuntu video on the Mac over QUIC & Tailscale (`quickmote-protocol`, `quickmote-media`, `quickmote-transport`, `quickmote-m2`, `apps/macos-viewer`):** Independent version/feature negotiation, Quinn QUIC video datagrams, `TailscaleOnly` enforcement, pinned SHA-256 ephemeral TLS, `QM2H` in-process VideoToolbox decoding, and the native SwiftUI viewer with EN/PL diagnostics HUD. See [docs/m2-quic-video.md](docs/m2-quic-video.md).
- **Milestone M3 — Control Ubuntu from the Mac over QUIC (`quickmote-protocol`, `quickmote-input`, `quickmote-transport`, `quickmote-m2`, `apps/macos-viewer`):** Channel-1 pointer datagrams, priority-30 reliable `InputEvents`, macOS-to-Linux keymap + Polish diacritics (`ą ć ę ł ń ó ś ź ż`), Wayland RemoteDesktop injection, native SwiftUI input capture (`QM3P`/`QM3I`), and `click-latency-bench`. Live cross-host Tailscale control remains `UNVERIFIED`. See [docs/m3-input-control.md](docs/m3-input-control.md).
- **Milestone M4 — Optimization, visual quality, network adaptation & RustDesk comparison (`quickmote-media`, `quickmote-transport`, `quickmote-m2`, `scripts/rustdesk-latency-bench.py`):** In-process Apple VideoToolbox (`17.538 ms` P50 720p60 loopback vs `182.416 ms` M3 FFmpeg pipes), objective PSNR/SSIM/Sobel text sharpness, adaptive bitrate/motion-to-still sharpness restoration & intentional FPS accounting, isolated network impairment matrix (`m4-matrix-bench`), and `compare-rustdesk` evaluator. Live Tailscale Quickmote vs RustDesk & high-speed camera latency remain `UNVERIFIED`. See [docs/m4-optimization-comparison.md](docs/m4-optimization-comparison.md).
- **Large-Screen (`5120 × 1440`) Optimization:** Hardware HEVC auto-selection above 4096 px (`VideoToolbox` + Linux Wayland `nvh265enc`/`h265parse` + macOS Swift viewer `IOSurface`), unthrottled BBR QUIC datagram streaming, and zero-allocation motion metrics — lifting `5120 × 1440` loopback from `33.8` to `88.8 FPS` and click latency from `58.8/120.6 ms` (FAIL) to `16.9/27.9 ms` P50/P95 (PASS). See [docs/large-screen-5120x1440-optimization.md](docs/large-screen-5120x1440-optimization.md).
- **Milestone M5 — Control the Mac from Ubuntu (`quickmote-capture`, `quickmote-input`, `quickmote-m2`, `apps/macos-viewer`, `apps/linux-viewer`):** Live macOS `ScreenCaptureKit` host capture (`QuickmoteMacCapture`, `1.48–1.90 ms` P50 capture, zero-picker reconnect), native CoreGraphics `CGEvent` host injection, Linux-to-macOS shortcut & Polish diacritic translation, native Linux GTK4 viewer (`--render linux-window`, EN/PL HUD), and `verify-macos` 5-state audit (`6.26 ms` 720p60 / `18.56 ms` 1440p60 QUIC loopback P50). Live cross-host Ubuntu→Mac Tailscale, locked screen, headless, and FileVault cold-reboot remain `UNVERIFIED` / documented platform limitations. See [docs/m5-macos-host.md](docs/m5-macos-host.md).
- **Milestone M6 — Complete MVP (`quickmote-mvp`, `quickmote-protocol`, `quickmote-transport`, `quickmote-m2`):** Persistent/portable mutual-TLS identities, single-use 5-min pairing codes & QR URIs, per-device permissions & instant revocation over QUIC, 2-min auto-reconnection & host display/lock state restoration, bidirectional loop-free QUIC UTF-8 clipboard sync, Tailscale peer catalog, full MVP CLI (`devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`), and `verify-mvp` (`96.6 ms` time-to-usable, `17.42 ms` P50 1440p60 loopback, `72.9 MB` RSS, `7.13 MB` release binary). Live cross-host Tailscale, RustDesk head-to-head, camera latency, OS lock/reboot transitions, and idle daemon/GUI shell metrics remain `UNVERIFIED`. See [docs/m6-mvp-verification.md](docs/m6-mvp-verification.md).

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

On Linux, run `python3 apps/linux-viewer/quickmote_linux_app.py` or install the launcher with `scripts/install-linux-desktop.sh`. Install `python3-qrcode` for local QR display on Ubuntu. The code and copyable pairing link work without it. Both desktop apps use the artwork and light/dark palette in `apps/desktop/Artwork`. To isolate 3/4-finger trackpad gestures from GNOME Wayland without logging out or joining the `input` group, run `sudo ./scripts/setup-linux-touchpad-udev.sh` once (grants `uaccess` only to `/dev/uinput` and physical touchpads, never keyboards).

On the host, open **Pairing code** under **This computer**. This turns on incoming access. On the other computer, choose **Add Device → Pair with Code**. Use **Manual** for an existing trusted device. The device menu (**…**) contains permissions and revocation. Session controls live in the title bar. In Linux full screen, use Ctrl+Alt+Shift+F to return to the window and Ctrl+Alt+Shift+S to toggle diagnostics.

```sh
scripts/build-macos-app.sh
open dist/Quickmote.app
```

The build signs the app and its helpers locally with the only valid Apple Development identity when exactly one is available. To choose a certificate explicitly, set `QUICKMOTE_CODESIGN_IDENTITY` to its signing identity. Reuse the same identity for subsequent builds. Without a unique identity, a fresh build uses ad-hoc signing and warns that macOS may forget privacy grants after updates. Set the value to `-` for an explicit ad-hoc build. Use `QUICKMOTE_DIST_DIR` to stage a separate build while the current app is running.

After changing signing identity, open **System Settings → Privacy & Security → Accessibility**. If an old Quickmote entry is already enabled and the running app still lacks access, remove that entry and add the running copy using **Show app in Finder**. Only enable Input Monitoring if the viewer reports it is missing. Return to Quickmote to retry. Diagnostics (Control+Option+D) distinguish native multitouch from translated shortcuts and show the Mac filter status. On hosts without native touchpad support, a three- or four-finger horizontal swipe switches GNOME workspaces and a vertical swipe toggles the overview.

### M0 Capability Probe & M1 Benchmarks

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### M2–M4 QUIC Video, Input Control, Optimization Matrix & RustDesk Comparison

```sh
# Local QUIC loopback, M3/M4 click-to-display & isolated 4-scenario M4 matrix benchmarks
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
cargo run -p quickmote-m2 -- compare-rustdesk --quickmote <qm.json> --rustdesk <rd.json> --json

# Build, test, and self-test the native macOS SwiftUI viewer & ScreenCaptureKit helper + Linux GTK4 viewer
(cd apps/macos-viewer && swift test && swift build && .build/debug/QuickmoteViewer --self-test && .build/debug/QuickmoteMacCapture --self-test)
python3 apps/linux-viewer/quickmote_linux_viewer.py --self-test

# M5–M6: Verify macOS host (M5), Complete MVP (M6), and manage paired devices/sessions
cargo run --release -p quickmote-m2 -- verify-macos --text
cargo run --release -p quickmote-m2 -- verify-mvp --width 2560 --height 1440 --fps 60 --clicks 8 --pace-realtime --json
cargo run --release -p quickmote-m2 -- pair --name ubuntu-host --addr <ip>:4433 --text
cargo run --release -p quickmote-m2 -- devices --json
cargo run --release -p quickmote-m2 -- connect ubuntu-desktop --reconnect-window-secs 120 --json
cargo run --release -p quickmote-m2 -- status --json && cargo run --release -p quickmote-m2 -- diagnostics --json

# Stream & control Mac host from Ubuntu over Tailscale (M5: Ubuntu -> Mac)
cargo run --release -p quickmote-m2 -- host --bind <mac-tailscale-ip>:4433 --source macos --input macos --encoder videotoolbox --width 2560 --height 1440 --fps 60
cargo run --release -p quickmote-m2 -- client --connect <mac-tailscale-ip>:4433 --fingerprint <sha256-hex> --render linux-window --input-mode auto-translate --lang pl

# Stream & control Ubuntu host from Mac over Tailscale (M2–M4: Mac -> Ubuntu)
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

## Repository Boundaries

- **Private repo & local-only verification:** While this repository is private, GitHub Actions workflows (`.github/workflows/`) are disabled and verification runs locally via `proofly run` and Cargo.
- **No private data in Git:** Never commit personal home-directory paths, Tailscale IP addresses or tailnet hostnames, device IDs, credentials, SSH keys, or local-only requirement notes. The `repo-hygiene` Proofly Check enforces these boundaries locally.
