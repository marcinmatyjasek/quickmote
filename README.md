# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

- **Architecture:** Shared Rust core for signaling, media pipeline, and input/session state over direct peer-to-peer QUIC ([Quinn](https://github.com/quinn-rs/quinn)) across your Tailscale tailnet.
- **Video pipeline:** Hardware-first H.264 encode/decode (VA-API / NVENC on Linux, VideoToolbox on macOS) with low-latency frame pacing.
- **Planned native UIs:** SwiftUI (macOS), GTK4 (Linux/Ubuntu), and Kotlin with Jetpack Compose (Android), with planned English and Polish localization.
- **Primary performance target (unmeasured):** Cut RustDesk's median click-to-display latency in half at comparable visual quality. This is an unmeasured design target to be benchmarked in later milestones (M4), not a measured result.

## Current Status (Milestones M0 & M1)

- **Milestone M0 — Feasibility baseline (`quickmote-probe`):** Read-only, zero-dependency Rust CLI probe (`crates/quickmote-probe`) classifying host capabilities (`confirmed`, `unavailable`, `missing_permission`, `unknown`) and the 5-state host session matrix (`active_desktop`, `locked_screen`, `no_signed_in_user`, `post_reboot_pre_login`, `headless_no_monitor`). See [docs/m0-feasibility.md](docs/m0-feasibility.md).
- **Milestone M1 — Capture & hardware-first H.264 encoding core:**
  - **`quickmote-media`** (`crates/quickmote-media`): Hardware-first H.264 codec negotiation (`vaapi` -> `nvenc` -> `videotoolbox` -> `software-x264`), manual override, Annex-B NAL parser with multi-slice access-unit framing, FFmpeg H.264 encoder adapter, and exact nearest-rank latency/FPS/bitrate telemetry.
  - **`quickmote-capture`** (`crates/quickmote-capture`): `FrameSource` abstraction, deterministic synthetic source, atomic `0600` `restore_token` store, Wayland `xdg-desktop-portal` ScreenCast lifecycle, Linux PipeWire/X11 capture plans, and 5-state Ubuntu M1 experiment matrix.
  - **`quickmote-m1-bench`** (`crates/quickmote-m1-bench`): Capture-to-H.264 benchmark CLI (`run`) and deterministic Ubuntu verification CLI (`verify-ubuntu`). Live `<ubuntu-host>` 5-state capture and VA-API/NVENC measurements remain `UNVERIFIED` pending execution on the Ubuntu host. See [docs/m1-capture-encode.md](docs/m1-capture-encode.md).

## Prerequisites

- **Rust toolchain (edition 2021):** `rustc`, `cargo`, `rustfmt`, and `clippy`.
- **FFmpeg (`ffmpeg`):** Required for live H.264 encoding benchmarks in `quickmote-m1-bench`.
- **Tailscale:** Installed and logged into your tailnet for live `network.tailscale` peer path detection in `quickmote-probe`.
- **Proofly CLI (optional):** `proofly` for running the local verification Gate configured in `proofly.config.json`.
- **Linux/Ubuntu inspection & capture utilities (on Ubuntu hosts):** `vainfo` (`libva-utils`), `lspci` (`pciutils`), `nvidia-smi` (NVIDIA hosts), PipeWire, and `gstreamer1.0-tools` / `gstreamer1.0-pipewire`.

## Commands

### Run the M0 Capability Probe

```sh
# Human-readable and RFC 8259 JSON reports (schema_version: 1)
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
cargo run -p quickmote-probe -- --help
cargo run -p quickmote-probe -- --version
```

### Run M1 Capture-to-H.264 Benchmarks & Ubuntu Verification

```sh
# Local synthetic capture -> hardware-first H.264 benchmark (unpaced and 60 FPS realtime-paced)
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --json
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json

# Software libx264 baseline comparison
cargo run -p quickmote-m1-bench -- run --source synthetic --encoder x264 --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json

# Ubuntu M1 5-state verification (reports UNVERIFIED honestly on non-Linux hosts)
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### Run on an Ubuntu Host

Because M0/M1 did not have non-interactive remote access to `<ubuntu-host>`, run directly on the Ubuntu machine (active desktop, then locked/headless/post-reboot states per [docs/m1-capture-encode.md](docs/m1-capture-encode.md)):

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
cargo run -p quickmote-m1-bench -- verify-ubuntu --json
```

### Local Verification

Run the primary local Gate with Proofly:

```sh
proofly run
```

Equivalent direct Cargo verification commands:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
```

## Repository Boundaries

- **Private repo & local-only verification:** While this repository is private, GitHub Actions workflows (`.github/workflows/`) are disabled and verification runs locally via `proofly run` and Cargo.
- **No private data in Git:** Never commit personal home-directory paths, Tailscale IP addresses or tailnet hostnames, device IDs, credentials, SSH keys, or local-only requirement notes. The `repo-hygiene` Proofly Check enforces these boundaries locally.
