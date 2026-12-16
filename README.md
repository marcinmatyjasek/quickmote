# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

- **Architecture:** Shared Rust core for signaling, media pipeline, and bidirectional input/session state over direct peer-to-peer QUIC ([Quinn](https://github.com/quinn-rs/quinn)) across your Tailscale tailnet.
- **Video & input pipeline:** Hardware-first H.264 encode/decode (VA-API / NVENC on Linux, VideoToolbox / `VTDecompressionSession` on macOS) with low-latency frame pacing, unreliable pointer datagrams (channel `1`), and priority-30 reliable input events.
- **Native UIs:** SwiftUI (macOS — M2/M3 viewer in `apps/macos-viewer`), planned GTK4 (Linux/Ubuntu), and Kotlin with Jetpack Compose (Android), with English and Polish localization.
- **Primary performance target (unmeasured):** Cut RustDesk's median click-to-display latency in half at comparable visual quality. This is an unmeasured design target to be benchmarked in M4, not a measured result.

## Current Status (Milestones M0–M3)

- **Milestone M0 — Feasibility baseline (`quickmote-probe`):** Read-only, zero-dependency Rust CLI probe (`crates/quickmote-probe`) classifying host capabilities and the 5-state host session matrix. See [docs/m0-feasibility.md](docs/m0-feasibility.md).
- **Milestone M1 — Capture & hardware-first H.264 encoding (`quickmote-media`, `quickmote-capture`, `quickmote-m1-bench`):** Hardware-first H.264 codec negotiation, Annex-B framing, Wayland Mutter/Portal ScreenCast capture with `0600` `restore_token` persistence, and 5-state Ubuntu verification (Scenarios 1–2 verified; 3–5 remain `UNVERIFIED`). See [docs/m1-capture-encode.md](docs/m1-capture-encode.md).
- **Milestone M2 — Ubuntu video on the Mac over QUIC & Tailscale (`quickmote-protocol`, `quickmote-media`, `quickmote-transport`, `quickmote-m2`, `apps/macos-viewer`):** Independent version/feature negotiation, Quinn QUIC video datagrams, `TailscaleOnly` enforcement, pinned SHA-256 ephemeral TLS, `QM2H` in-process VideoToolbox decoding, and the native SwiftUI viewer with EN/PL diagnostics HUD. See [docs/m2-quic-video.md](docs/m2-quic-video.md).
- **Milestone M3 — Control Ubuntu from the Mac over QUIC (`quickmote-protocol`, `quickmote-input`, `quickmote-transport`, `quickmote-m2`, `apps/macos-viewer`):**
  - Pointer datagrams (channel `1`, `PointerOrderFilter`) and priority-30 reliable `InputEvents` stream gated by `FeatureFlags::INPUT_CONTROL`.
  - macOS-to-Linux keymap, Polish diacritics (`ą ć ę ł ń ó ś ź ż`) via XKB Unicode keysyms, `AutoTranslate`/`Physical`/`Custom` shortcuts with terminal `Ctrl` preservation, customizable local shortcuts (`Ctrl+Option+D/Esc/F/L/Q`), and Wayland RemoteDesktop host injection.
  - Native macOS SwiftUI input capture (`QM3P`/`QM3I`), real-clock `click-latency-bench`, and `scripts/click-latency-target.py`. Live cross-host Ubuntu -> Mac control and Tailscale click-to-display latency remain `UNVERIFIED`. See [docs/m3-input-control.md](docs/m3-input-control.md).

## Prerequisites

- **Rust toolchain (edition 2021):** `rustc`, `cargo`, `rustfmt`, and `clippy`.
- **FFmpeg (`ffmpeg`):** Required for live H.264 encode/decode benchmarks in `quickmote-m1-bench` and `quickmote-m2`.
- **Swift toolchain (macOS 13+):** `swift` for building and testing `apps/macos-viewer`.
- **Python 3 (`python3`):** Optional GTK3/Tkinter target (`scripts/click-latency-target.py`) for live click-to-display latency benchmarks.
- **Tailscale:** Installed and logged into your tailnet for live peer path detection and Tailscale QUIC sessions.
- **Proofly CLI (optional):** `proofly` for running the local verification Gate configured in `proofly.config.json`.
- **Linux/Ubuntu host utilities:** `vainfo`, `lspci`, `nvidia-smi` (NVIDIA hosts), PipeWire, and `gstreamer1.0-tools` / `gstreamer1.0-pipewire`.

## Commands

### M0 Capability Probe & M1 Benchmarks

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### M2/M3 QUIC Video, Input Control, Click-Latency Benchmark & macOS Viewer

```sh
# Local QUIC video loopback & M3 real-clock click-to-display loopback benchmarks
cargo run -p quickmote-m2 -- loopback-bench --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -p quickmote-m2 -- click-latency-bench --encoder fake --decoder fake --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json

# Build, test, and self-test the native macOS SwiftUI viewer
(cd apps/macos-viewer && swift test && swift build && .build/debug/QuickmoteViewer --self-test)

# Stream & control Ubuntu host over Tailscale from Mac (replace placeholders with tailnet values)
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
