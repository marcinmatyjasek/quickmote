# Milestone M1 — Ubuntu Capture & Hardware-First H.264 Encoding Pipeline

This document records the Milestone M1 architecture, TDD test seams, local synthetic pipeline validation on `<mac-host>`, the five-state `<ubuntu-host>` experiment runbook, and remaining verification gaps.

All host-identifying details, personal paths, device IDs, and tailnet addresses are intentionally omitted.

---

## Scope & Status Summary

| Area | Status | Summary |
| --- | --- | --- |
| **Shared media crate (`quickmote-media`)** | **Implemented & Verified Locally** | Hardware-first H.264 codec negotiation (`vaapi` -> `nvenc` -> `videotoolbox` -> `software-x264`), manual override, Annex-B NAL parsing & multi-slice access-unit framing, FFmpeg H.264 subprocess adapter, deterministic `FakeVideoEncoder`, and exact nearest-rank latency/FPS/bitrate metrics (24 tests). |
| **Capture crate (`quickmote-capture`)** | **Implemented & Verified Locally** | `FrameSource` abstraction, deterministic `SyntheticFrameSource`, atomic `0600` `restore_token` persistence, Wayland `xdg-desktop-portal` ScreenCast lifecycle & `gdbus` command builder/parser, Linux PipeWire/X11 capture plans, and 5-state M1 experiment matrix model (22 tests). |
| **Benchmark & verifier CLI (`quickmote-m1-bench`)** | **Implemented & Verified Locally** | End-to-end capture-to-H.264-encode runner (`run`) and deterministic Ubuntu verification evaluator (`verify-ubuntu`) emitting sanitized text and RFC 8259 JSON reports (16 tests). |
| **Local `<mac-host>` synthetic pipeline** | **Verified Locally** | Live end-to-end `SyntheticFrameSource` -> `FfmpegH264Encoder` runs verified with both `videotoolbox` and `software-x264`, producing valid Annex-B H.264 streams with `0` dropped frames. |
| **Live `<ubuntu-host>` 5-state capture & hardware encode** | **`UNVERIFIED`** | Not executed in M1 due to lack of non-interactive remote access to `<ubuntu-host>` (no authorized SSH alias and Tailscale SSH disabled). All 5 Ubuntu session scenarios and VA-API/NVENC runtime performance remain `UNVERIFIED`. |

---

## Architecture & TDD Seams

Milestone M1 is structured around three small, zero-external-runtime-framework Rust crates with deterministic test seams so protocol, framing, lifecycle, and metric invariants are verified without requiring a live Wayland compositor or GPU during unit/integration tests:

### 1. `crates/quickmote-media` (24 tests)

- **Codec negotiation (`negotiate.rs`):** `CodecNegotiator::negotiate` intersects host/client codecs and selects hardware-first backends in deterministic preference order (`VaApi` -> `Nvenc` -> `VideoToolbox`) before falling back to `SoftwareX264` with `fallback_used: true` under `EncoderSelectionPolicy::AutoHardwareFirst`. Supports `HardwareOnly` (rejects software fallback) and `Manual { codec, backend }` override.
- **Annex-B parser & multi-slice AU framing (`h264.rs`):** `parse_annex_b_nals` handles 3- and 4-byte start codes and leading garbage. `AnnexBAccessUnitSplitter` reassembles streaming byte chunks into complete access units, keeping multi-slice frames intact by decoding `first_mb_in_slice` (unsigned Exp-Golomb `ue(v)`) rather than splitting on every VCL NAL, and exposes `contains_keyframe` and `contains_parameter_sets`.
- **Encoder seam (`encoder.rs`):** `VideoEncoder` trait backed by:
  - `FakeVideoEncoder` for fast, deterministic in-memory Annex-B GOP tests.
  - `FfmpegH264Encoder` using pure, unit-tested `build_ffmpeg_args` (supporting VA-API render nodes, NVENC, VideoToolbox, and `libx264` zerolatency) and `parse_ffmpeg_encoders_output`.
- **Telemetry (`metrics.rs`):** `MetricsCollector` computes exact nearest-rank percentiles (`min`, `mean`, `p50`, `p95`, `p99`, `max`) for capture, encode, and total frame latency alongside achieved FPS, average bitrate (kbps), and drop rate.

### 2. `crates/quickmote-capture` (22 tests)

- **Frame & source seam (`frame.rs`, `synthetic.rs`):** `FrameSource` trait (`info`, `next_frame`, `stop`) with `SyntheticFrameSource` emitting deterministic moving test patterns and corner markers, supporting both unpaced throughput mode and `--pace-realtime` 60 FPS pacing.
- **`restore_token` persistence (`token_store.rs`):** `RestoreTokenStore` trait with `InMemoryTokenStore` (for tests) and `FileTokenStore` (atomic temp-file + rename writes with Unix `0600` permissions, rejecting unsafe characters).
- **Wayland ScreenCast portal lifecycle (`portal.rs`):** `PortalSessionManager` operates against a mockable `PortalBackend` seam to verify:
  - First interactive connection saves the returned `restore_token` (`PersistMode::UntilRevoked`).
  - Subsequent reconnect passes the persisted token, skips the display picker (`display_picker_shown: false`), and rotates updated tokens atomically.
  - Stale/rejected tokens are cleared; unattended mode fails without re-prompting, while interactive fallback closes the old session and retries once.
  - Pure `GdbusPortalArgsBuilder` and GVariant response parser reject unsafe characters and extract PipeWire `node_id`, frame dimensions, and `restore_token`.
- **Linux capture plans & 5-state matrix (`linux.rs`, `matrix.rs`):** `select_linux_capture_strategy` models Wayland/X11/locked/no-session/headless states explicitly; `build_pipewire_gstreamer_plan` and `build_x11grab_ffmpeg_plan` construct validated subprocess command plans; `M1ExperimentMatrix` tracks all five `M1ScenarioId` outcomes (`PASSED`, `FAILED`, `UNVERIFIED`).

### 3. `crates/quickmote-m1-bench` (16 tests)

- **Pipeline runner (`pipeline.rs`):** Connects any `FrameSource` to any `VideoEncoder`, validates Annex-B framing across all emitted packets, accounts for dropped and flushed frames, and optionally writes raw `.h264` Annex-B output.
- **Deterministic Ubuntu verifier (`verify.rs`):** `evaluate_ubuntu_verification` unconditionally emits `UNVERIFIED` with all five matrix scenarios marked `UNVERIFIED` on non-Linux hosts, and on Linux evaluates live probe, session strategy, and benchmark output without claiming pass for unexercised session states.
- **Sanitized output (`format.rs`, `cli.rs`):** Emits human-readable text or RFC 8259 JSON (`schema_version: 1`) sanitized via `quickmote_probe::sanitize::sanitize_text`.

---

## Local Pipeline Validation (`<mac-host>` — Synthetic Source + H.264 Encode)

> **Important scope boundary:** The measurements below were collected on `<mac-host>` (`macos-aarch64`, Apple M4 Pro) using `SyntheticFrameSource` and local `ffmpeg`. They validate the Rust capture-to-encode pipeline, Annex-B stream framing, and latency telemetry end-to-end, and are **NOT** Ubuntu host capture or VA-API/NVENC measurements.

### Measured Local Runs (1280x720, target 60 FPS, 30 frames, 6000 kbps target)

| Run Mode | Encoder Backend | HW Accel | Frames (Enc/Drop) | Valid Annex-B | Keyframes / Size | Elapsed (ms) | Achieved FPS | Avg Bitrate (kbps) | Capture P50 / P95 (ms) | Encode P50 / P95 / Max (ms) | Total P50 / P95 / Max (ms) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| Unpaced (`--encoder auto`) | `videotoolbox` | `true` | `30 / 0` | `true` | `1` / `18,982 B` | `205.405` | `146.053` | `739.300` | `0.119 / 0.203` | `37.786 / 111.700 / 135.851` | `37.901 / 111.821 / 136.198` |
| Realtime (`--encoder auto --pace-realtime`) | `videotoolbox` | `true` | `30 / 0` | `true` | `1` / `18,982 B` | `499.925` | `60.009` | `303.758` | `0.176 / 0.340` | `114.711 / 124.793 / 126.526` | `114.834 / 124.969 / 126.734` |
| Realtime (`--encoder x264 --pace-realtime`) | `software-x264` | `false` | `30 / 0` | `true` | `1` / `106,860 B` | `494.683` | `60.645` | `1728.137` | `0.212 / 0.319` | `17.882 / 24.476 / 28.825` | `18.120 / 24.710 / 29.121` |

### Commands Executed on `<mac-host>`

```sh
cargo run -q -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --json
cargo run -q -p quickmote-m1-bench -- run --source synthetic --encoder auto --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -q -p quickmote-m1-bench -- run --source synthetic --encoder x264 --width 1280 --height 720 --fps 60 --frames 30 --pace-realtime --json
cargo run -q -p quickmote-m1-bench -- verify-ubuntu --json
```

### Interpretation of Unpaced vs. `--pace-realtime` Latency

- **Why unpaced mode differs from `--pace-realtime`:** Without `--pace-realtime`, `SyntheticFrameSource` pushes raw frames as fast as the CPU generates them (`~0.12 ms/frame`) into FFmpeg's stdin pipe buffer (`146.05 FPS` aggregate throughput). As a result, per-frame `encode_ms` includes stdin pipe queuing residency rather than realistic 60 FPS steady-state latency.
- **Why `--pace-realtime` matters:** Pacing frame submission at the target 60 FPS cadence (`16.67 ms` interval) yields realistic steady-state stream timing (`60.01 FPS` for `videotoolbox`, `60.65 FPS` for `software-x264`).
- **Observed subprocess buffering finding:** Under `--pace-realtime`, `software-x264` (`-tune zerolatency`) achieves `17.88 ms` P50 encode latency, whereas FFmpeg's `h264_videotoolbox` adapter shows `114.71 ms` P50 (`~7` frames at 60 FPS) due to multi-frame internal buffering in the FFmpeg CLI VideoToolbox wrapper. This confirms that direct in-process hardware encoding APIs (VA-API/NVENC on Ubuntu, native VideoToolbox in M5) should be evaluated carefully against FFmpeg subprocess buffering when targeting `< 30 ms` click-to-display latency in M2/M4.
- **Honest `verify-ubuntu` behavior on `<mac-host>`:** Running `quickmote-m1-bench verify-ubuntu --json` on `<mac-host>` returned `"status": "UNVERIFIED"` (`platform: "macos-arm64"`) with all 5 Ubuntu scenarios honestly marked `"UNVERIFIED"`.

---

## Ubuntu 5-State Experiment Runbook (`<ubuntu-host>` — Pending Live Execution)

Run the following reproducible procedures directly on `<ubuntu-host>` after installing prerequisites (`rustc`/`cargo`, `ffmpeg`, `libva-utils`, `pciutils`, `gstreamer1.0-tools`, `gstreamer1.0-pipewire`, and `nvidia-smi` if an NVIDIA GPU is present). Record sanitized JSON outputs only (no personal paths, usernames, or tailnet addresses).

### Scenario 1 — Active desktop with physical monitor (`active_desktop_with_monitor` / `active-desktop-with-monitor`)

- **Precondition:** Signed-in unlocked Ubuntu desktop session with a connected physical monitor.
- **Commands:**
  ```sh
  cargo run -p quickmote-probe -- --json
  cargo run -p quickmote-m1-bench -- verify-ubuntu --json
  cargo run -p quickmote-m1-bench -- run --source auto --encoder auto --width 1280 --height 720 --fps 60 --frames 180 --output-h264 /tmp/quickmote-m1-active.h264 --json
  ffprobe -v error -show_entries stream=codec_name,width,height,pix_fmt -of default=noprint_wrappers=1 /tmp/quickmote-m1-active.h264
  ```
- **Pass criteria:** `verify-ubuntu` returns `status: "PASS"`, `active-desktop-with-monitor` is `PASSED`, `valid_annex_b_stream === true`, `frames_dropped === 0`, hardware encoder (`vaapi` or `nvenc`) selected (or fallback explicitly recorded with reason), and `ffprobe` decodes valid H.264 metadata.
- **Fail criteria:** Capture hangs/errors, invalid Annex-B stream, excessive frame drops, or undocumented fallback.

### Scenario 2 — Reconnecting without a display picker via `restore_token` (`reconnect_without_display_picker` / `reconnect-without-display-picker`)

- **Precondition:** Wayland desktop session where Scenario 1 completed one interactive ScreenCast portal consent and persisted a `restore_token` via `FileTokenStore` (`0600` permissions).
- **Commands:**
  ```sh
  # First run establishes and persists the restore_token (interactive picker allowed once)
  cargo run -p quickmote-m1-bench -- run --source wayland --encoder auto --width 1280 --height 720 --fps 60 --frames 60 --json
  # Second run must reuse the saved restore_token without triggering a local picker
  cargo run -p quickmote-m1-bench -- run --source wayland --encoder auto --width 1280 --height 720 --fps 60 --frames 60 --json
  ```
- **Pass criteria:** On the second connection, `used_restore_token === true`, `display_picker_shown === false`, valid Annex-B frames are emitted, and rotated tokens persist atomically with `0600` permissions.
- **Fail criteria:** Portal displays a second local consent/display picker dialog, rejects a valid token without explanation, or fails to stream frames.

### Scenario 3 — Headless / without a physical monitor (`headless_no_monitor` / `headless-no-monitor`)

- **Precondition:** `<ubuntu-host>` booted or switched to `0` connected physical DRM outputs (`/sys/class/drm/*/status` shows no `connected` monitor).
- **Commands:**
  ```sh
  cargo run -p quickmote-probe -- --json
  cargo run -p quickmote-m1-bench -- verify-ubuntu --json
  cargo run -p quickmote-m1-bench -- run --source auto --encoder auto --width 1280 --height 720 --fps 60 --frames 60 --json
  ```
- **Pass criteria:** Either Mutter/Wayland virtual monitor (`gnome-remote-desktop` / virtual output) captures real frames and produces a valid Annex-B H.264 stream, OR the exact compositor limitation is recorded and the required mitigation (virtual display driver vs. HDMI/DisplayPort dummy plug) is verified and documented.
- **Fail criteria:** Silent black/empty stream reported as pass, or undocumented capture hang.

### Scenario 4 — Locked screen (`locked_screen` / `locked-screen`)

- **Precondition:** Active desktop session locked (`loginctl lock-session` or screen lock triggered; run commands over SSH into the user session).
- **Commands:**
  ```sh
  loginctl show-session "$XDG_SESSION_ID" -p LockedHint -p State -p Type
  cargo run -p quickmote-probe -- --json
  cargo run -p quickmote-m1-bench -- verify-ubuntu --json
  ```
- **Pass criteria:** Behavior while locked is explicitly observed and classified: either continuous/resumable capture works, or portal/compositor pause is detected honestly with a structured error (`CaptureError::SessionLocked`) and clean recovery upon unlock without leaking stale tokens.
- **Fail criteria:** Process crashes, deadlocks, deletes a valid `restore_token`, or misreports locked capture as active.

### Scenario 5 — No active session & startup after reboot (`no_active_session_and_post_reboot` / `no-active-session-and-post-reboot`)

- **Precondition:** `<ubuntu-host>` freshly rebooted (or all GUI users logged out) at the display manager (GDM/SDDM) greeter, before interactive local sign-in. Run over SSH after confirming whether disk encryption (LUKS) requires local unlock.
- **Commands:**
  ```sh
  loginctl list-sessions
  cargo run -p quickmote-probe -- --json
  cargo run -p quickmote-m1-bench -- verify-ubuntu --json
  ```
- **Pass criteria:** Boot/LUKS behavior and GDM greeter capture feasibility (`gnome-remote-desktop` system mode vs. user-session-only capture) are observed and explicitly recorded; `quickmote-m1-bench` classifies the session honestly (`CaptureError::NoActiveSession` / `UNVERIFIED` or `PASSED` if system-level capture is configured).
- **Fail criteria:** Unhandled crash or claiming unattended post-reboot capture works when local login or LUKS unlock is required.

---

## Verification Gaps & Next Concrete Step

### Remaining `UNVERIFIED` Items on `<ubuntu-host>`

1. Ubuntu release, kernel, display server (Wayland vs. X11), and desktop compositor on `<ubuntu-host>`.
2. GPU model, `/dev/dri/renderD*` permissions, and real VA-API (`h264_vaapi`) or NVENC (`h264_nvenc`) encode throughput, P50/P95/P99 latency, and bitrate behavior at 720p/1080p 60 FPS.
3. Live `xdg-desktop-portal` ScreenCast `restore_token` behavior across reconnects, session locks, and compositor restarts.
4. Headless virtual output availability vs. physical dummy plug requirement.
5. Post-reboot / greeter remote login feasibility and disk encryption (LUKS) constraints.

### Next Concrete Commands to Run on `<ubuntu-host>`

```sh
# 1. Capture sanitized host hardware, GPU, display, and portal baseline
cargo run -p quickmote-probe -- --json

# 2. Run the automated M1 Ubuntu verification matrix
cargo run -p quickmote-m1-bench -- verify-ubuntu --json

# 3. Run the full local Proofly Gate including the advisory live Ubuntu check
proofly run
```
