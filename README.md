# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

- **Architecture:** Shared Rust core for signaling, media pipeline, and input/session state over direct peer-to-peer QUIC ([Quinn](https://github.com/quinn-rs/quinn)) across your Tailscale tailnet.
- **Video pipeline:** Hardware-first H.264 encode/decode (VA-API / NVENC on Linux, VideoToolbox on macOS) with low-latency frame pacing and dependency-aware stale-frame skipping.
- **Native UIs:** SwiftUI (macOS — initial M2 viewer in `apps/macos-viewer`), planned GTK4 (Linux/Ubuntu), and Kotlin with Jetpack Compose (Android), with English and Polish localization.
- **Primary performance target (unmeasured):** Cut RustDesk's median click-to-display latency in half at comparable visual quality. This is an unmeasured design target to be benchmarked in M4, not a measured result.

## Current Status (Milestones M0, M1 & M2)

- **Milestone M0 — Feasibility baseline (`quickmote-probe`):** Read-only, zero-dependency Rust CLI probe (`crates/quickmote-probe`) classifying host capabilities (`confirmed`, `unavailable`, `missing_permission`, `unknown`) and the 5-state host session matrix. See [docs/m0-feasibility.md](docs/m0-feasibility.md).
- **Milestone M1 — Capture & hardware-first H.264 encoding (`quickmote-media`, `quickmote-capture`, `quickmote-m1-bench`):** Hardware-first H.264 codec negotiation, Annex-B framing, Wayland Mutter/Portal ScreenCast capture with `0600` `restore_token` persistence, and 5-state Ubuntu verification. Live Ubuntu Scenarios 1–2 verified; Scenarios 3–5 remain `UNVERIFIED`. See [docs/m1-capture-encode.md](docs/m1-capture-encode.md).
- **Milestone M2 — Ubuntu video on the Mac over QUIC & Tailscale (`quickmote-protocol`, `quickmote-media`, `quickmote-transport`, `quickmote-m2`, `apps/macos-viewer`):**
  - Independent protocol version/feature negotiation, QUIC traffic priority mapping, video datagram fragmentation, and dependency-aware stale-frame reassembly (`crates/quickmote-protocol`).
  - Hardware-first H.264 decoding (`VideoToolbox` / `VA-API` / `NVENC` / software fallback) and client FPS/decode/render/RTT/drop telemetry (`crates/quickmote-media`).
  - Quinn QUIC datagram + control-stream transport with `TailscaleOnly` enforcement and pinned SHA-256 ephemeral TLS (`crates/quickmote-transport`).
  - Runnable `quickmote-m2` CLI (`host`, `client`, `loopback-bench`) and native SwiftUI macOS desktop viewer (`apps/macos-viewer`) with EN/PL diagnostics HUD. Live cross-host Ubuntu -> Mac Tailscale run remains `UNVERIFIED`. See [docs/m2-quic-video.md](docs/m2-quic-video.md).

## Prerequisites

- **Rust toolchain (edition 2021):** `rustc`, `cargo`, `rustfmt`, and `clippy`.
- **FFmpeg (`ffmpeg`):** Required for live H.264 encode/decode benchmarks in `quickmote-m1-bench` and `quickmote-m2`.
- **Swift toolchain (macOS 13+):** `swift` for building and testing `apps/macos-viewer`.
- **Tailscale:** Installed and logged into your tailnet for live peer path detection and Tailscale QUIC sessions.
- **Proofly CLI (optional):** `proofly` for running the local verification Gate configured in `proofly.config.json`.
- **Linux/Ubuntu capture utilities (on Ubuntu hosts):** `vainfo`, `lspci`, `nvidia-smi` (NVIDIA hosts), PipeWire, and `gstreamer1.0-tools` / `gstreamer1.0-pipewire`.

## Commands

### M0 Capability Probe

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
```

### M1 Capture-to-H.264 Benchmarks & Ubuntu Verification

```sh
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### M2 QUIC Video Loopback, Host/Client & macOS SwiftUI Viewer

```sh
# Local end-to-end Quinn QUIC loopback benchmark (encode -> QUIC datagrams -> decode -> sink)
cargo run -p quickmote-m2 -- loopback-bench --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json

# Build & self-test the native macOS SwiftUI viewer
(cd apps/macos-viewer && swift test && swift build && .build/debug/QuickmoteViewer --self-test)

# Stream from Ubuntu host over Tailscale and view on Mac (replace placeholders with tailnet values)
cargo run -p quickmote-m2 -- host --bind <ubuntu-tailscale-ip>:4433 --source wayland --unattended --encoder auto
cargo run -p quickmote-m2 -- client --connect <ubuntu-tailscale-ip>:4433 --fingerprint <sha256-hex> --render macos-window --lang pl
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
