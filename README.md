# Quickmote

Quickmote is a lightweight remote desktop application for accessing your own devices over [Tailscale](https://tailscale.com/). It is designed to operate without a Quickmote account, central relay/control server, or telemetry.

## Overview

- **Architecture:** Shared Rust core for signaling, media pipeline, and input/session state over direct peer-to-peer QUIC ([Quinn](https://github.com/quinn-rs/quinn)) across your Tailscale tailnet.
- **Video pipeline:** Hardware-first H.264 encode/decode (VA-API / NVENC on Linux, VideoToolbox on macOS) with low-latency frame pacing.
- **Planned native UIs:** SwiftUI (macOS), GTK4 (Linux/Ubuntu), and Kotlin with Jetpack Compose (Android), with planned English and Polish localization.
- **Primary performance target (unmeasured):** Cut RustDesk's median click-to-display latency in half at comparable visual quality. This is an unmeasured design target to be benchmarked in later milestones (M4), not a measured result.

## Current Status (Milestone M0)

Milestone M0 establishes the Rust workspace, local verification Gate, and host feasibility baseline:

- **`quickmote-probe`** (`crates/quickmote-probe`): A read-only, zero-dependency Rust CLI probe for macOS and Linux/Ubuntu hosts. It collects sanitized capability data without modifying OS configuration, prompting for permissions, or emitting private identifiers.
- **Explicit status classification:** Every capability and session-state assessment distinguishes `confirmed`, `unavailable`, `missing_permission`, and `unknown` instead of assuming installed frameworks or packages work at runtime.
- **5-state host session matrix:** Evaluates `active_desktop`, `locked_screen`, `no_signed_in_user`, `post_reboot_pre_login`, and `headless_no_monitor` for capture, input permissions, and local confirmation requirements.

See [docs/m0-feasibility.md](docs/m0-feasibility.md) for the current M0 findings, baseline host observations, feasibility matrix, blockers, and pending M1/M5 experiments.

## Prerequisites

- **Rust toolchain (edition 2021):** `rustc`, `cargo`, `rustfmt`, and `clippy`.
- **Tailscale:** Installed and logged into your tailnet if you want `quickmote-probe` to report live `network.tailscale` peer path status (`direct`, `relayed`, or `connected_no_peers`).
- **Proofly CLI (optional):** `proofly` for running the full local verification Gate configured in `proofly.config.json`.
- **Linux/Ubuntu inspection utilities (recommended on Ubuntu hosts):** `vainfo` (`libva-utils`), `lspci` (`pciutils`), and `nvidia-smi` (on NVIDIA hosts) improve hardware H.264 and GPU detection in `quickmote-probe`.

## Commands

### Run the Capability Probe Locally

```sh
# Human-readable report (default)
cargo run -p quickmote-probe -- --text

# Machine-readable RFC 8259 JSON report (schema_version: 1)
cargo run -p quickmote-probe -- --json

# CLI help and version
cargo run -p quickmote-probe -- --help
cargo run -p quickmote-probe -- --version
```

### Run the Probe on an Ubuntu Host

Because M0 did not have non-interactive access to the target Ubuntu host, run the probe directly on the Ubuntu machine:

1. Clone or copy this repository onto the Ubuntu host and ensure the Rust toolchain (`cargo`, `rustc`) is installed.
2. Run the probe from the workspace root inside an active desktop terminal (and optionally again over SSH or when locked/headless to compare session states):

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
```

3. Review the emitted capabilities and session matrix for:
   - **Display server & session (`session.desktop_environment`):** Wayland vs. X11 (`XDG_SESSION_TYPE`, `XDG_CURRENT_DESKTOP`, `loginctl`).
   - **Attached displays (`display.outputs`):** Connected vs. disconnected connectors under `/sys/class/drm` (or headless `0` connected outputs).
   - **GPU & hardware H.264 (`graphics.gpu_render_node`, `encoder.h264_hardware`):** `/dev/dri/renderD*`, `lspci`, VA-API H.264 encode entrypoints (`vainfo`), and NVIDIA GPU detection (`nvidia-smi`).
   - **Capture & input prerequisites (`capture.portal_prerequisites`, `input.remote_control_prerequisites`):** PipeWire, `xdg-desktop-portal`, `gnome-remote-desktop` / `grdctl`, and `/dev/uinput`.
   - **Tailscale transport (`network.tailscale`):** Whether the peer path is `direct` or `relayed`.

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
