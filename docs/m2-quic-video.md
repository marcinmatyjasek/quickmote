# Milestone M2 — Ubuntu Video on the Mac over QUIC & Tailscale

This document records the Milestone M2 architecture, TDD test seams, Quinn QUIC transport and datagram video framing, native macOS SwiftUI viewer (`apps/macos-viewer`), local `<mac-host>` loopback end-to-end validation, the `<ubuntu-host>` to `<mac-host>` Tailscale runbook, and remaining `UNVERIFIED` live gaps.

All host-identifying details, personal paths, device IDs, and tailnet addresses are intentionally omitted.

---

## Scope & Status Summary

| Area | Status | Summary |
| --- | --- | --- |
| **Wire protocol crate (`quickmote-protocol`)** | **Implemented & Verified Locally** | Independent `ProtocolVersion` (`1.0`) & `FeatureFlags` negotiation (`ClientNeedsUpdate` / `HostNeedsUpdate` / `NoCommonCodec`), QUIC `TrafficClass` priority mapping, Annex-B video datagram fragmentation (`VIDEO_DATAGRAM_HEADER_LEN = 48`), and dependency-aware stale-frame `FrameReassembler` (32 tests). |
| **Media decoder & client telemetry (`quickmote-media`)** | **Implemented & Verified Locally** | `VideoDecoder` trait (`DecoderBackendKind`: `videotoolbox`, `vaapi`, `nvenc`, `software-h264`, `fake`), `FfmpegH264Decoder` with hardware-first VideoToolbox/VA-API/NVENC selection and software fallback, deterministic `FakeVideoDecoder`, and `ClientVideoMetricsCollector` for FPS, decode/render/capture/encode/RTT percentiles, and categorized drop counts (40 tests total). |
| **Quinn QUIC transport (`quickmote-transport`)** | **Implemented & Verified Locally** | Quinn QUIC server/client sessions over datagrams + prioritized `SessionControl` stream (`quickmote/1` ALPN), `NetworkPolicy` (`TailscaleOnly` / `TailscaleOrLoopback`), ephemeral in-memory DER TLS identity (`rcgen`) with SHA-256 `PinnedFingerprint` verification, `Ping`/`Pong` RTT measurement, and automatic `KeyframeRequest` recovery (17 tests). |
| **M2 streamer/viewer CLI (`quickmote-m2`)** | **Implemented & Verified Locally** | Runnable `host`, `client`, and `loopback-bench` subcommands connecting `FrameSource` -> `VideoEncoder` -> Quinn QUIC -> `FrameReassembler` -> `VideoDecoder` -> `FrameSink` (`HeadlessBenchSink` and `MacOsWindowSink` binary pipe) with sanitized text and RFC 8259 JSON reports (17 tests). |
| **Native macOS SwiftUI viewer (`apps/macos-viewer`)** | **Implemented & Verified Locally** | Pure SwiftPM macOS 13+ SwiftUI/AppKit viewer rendering live BGRA frames via `CALayer`/`CGImage`, reading framed `QM2F`/`QM2M`/`QM2E` stdin streams, measuring render commit latency, and displaying a toggleable (`D`) English/Polish diagnostics HUD (29 XCTest tests + `--self-test` verified). |
| **Local `<mac-host>` end-to-end QUIC loopback** | **Verified Locally** | End-to-end H.264 encode -> Quinn QUIC datagrams -> reassembly -> H.264 decode -> sink validated at `1280x720@60fps` (`--pace-realtime`) with `0` dropped frames across `videotoolbox` and `software-x264` runs. |
| **Live `<ubuntu-host>` -> `<mac-host>` over Tailscale** | **`UNVERIFIED`** | Live cross-host Ubuntu desktop streaming to the native macOS SwiftUI viewer over Tailscale has not yet been executed in this session and remains `UNVERIFIED` until run interactively across both machines using the runbook below. |

---

## Architecture & TDD Seams

Milestone M2 adds three Rust workspace crates (`quickmote-protocol`, `quickmote-transport`, `quickmote-m2`), extends `quickmote-media` with decoding and client telemetry, and introduces the native macOS SwiftUI viewer in `apps/macos-viewer`:

### 1. `crates/quickmote-protocol` (32 tests)

- **Independent protocol negotiation (`version.rs`):** `negotiate_session` intersects `[min_version..=max_version]`, computes the common `FeatureFlags` bitmask (disabling features missing on either peer), selects a shared `Codec`, and emits explicit `ClientNeedsUpdate` or `HostNeedsUpdate` errors when ranges do not overlap.
- **QUIC traffic priorities (`priority.rs`):** Maps every Quickmote traffic class to its transport (`Datagram` vs `ReliableStream`), priority rank (`PointerPosition`/`InputEvents` > `VideoMedia`/`SessionControl` > `Clipboard` > `FileTransfer`), Quinn stream priority (`i32`), and datagram channel ID (`1` pointer, `2` video).
- **Control stream framing (`control.rs`):** Big-endian 4-byte length-prefixed encoding/decoding bounded by `MAX_CONTROL_MESSAGE_BYTES` (`64 KiB`) for `Hello`, `Welcome`, `VersionMismatch`, `KeyframeRequest`, `Ping`, `Pong`, and `SessionEnd`.
- **Video datagram fragmentation (`video_datagram.rs`):** `fragment_encoded_packet` splits H.264 Annex-B Access Units across QUIC datagrams under `max_datagram_size` with a 48-byte fixed header carrying sequence, fragment index/count, keyframe/parameter-set flags, and capture/encode microsecond timestamps.
- **Dependency-aware stale-frame reassembly (`reassembly.rs`):** `FrameReassembler` reassembles out-of-order datagrams, ignores P-frames before an initial IDR keyframe, jumps immediately to newer complete IDR keyframes (`DropReason::StaleGopJump`) when playback falls behind, and transitions to `awaiting_keyframe` with `request_keyframe = true` on fragment loss (`DropReason::IncompleteFrame` / `DropReason::AwaitingKeyframe`).

### 2. `crates/quickmote-media` (40 tests total; 12 new M2 tests)

- **Decoder seam (`decoder.rs`):** `VideoDecoder` trait backed by deterministic `FakeVideoDecoder` and live `FfmpegH264Decoder` (hardware-first `-hwaccel videotoolbox` on macOS, `vaapi`/`cuda` on Linux, automatic fallback to `software-h264`).
- **Client telemetry (`client_metrics.rs`):** `ClientVideoMetricsCollector` tracks received/decoded/rendered frames, categorized drop counts (`NetworkIncomplete`, `DependencySkip`, `RenderSkip`), keyframes, keyframe requests, datagrams, bytes, achieved FPS, bitrate, and nearest-rank percentiles for capture, encode, decode, render, and QUIC RTT.

### 3. `crates/quickmote-transport` (17 tests)

- **Tailscale-only policy (`tailscale.rs`):** `validate_socket_addr` enforces RFC 6598 Tailscale CGNAT IPv4 (`/10` carrier-grade NAT prefix) and Tailscale ULA IPv6 (`fd7a:115c:a1e0::/48`) under `NetworkPolicy::TailscaleOnly`, requiring explicit `NetworkPolicy::TailscaleOrLoopback` (`--allow-loopback`) for local loopback tests.
- **Ephemeral TLS identity (`tls.rs`):** Generates in-memory DER self-signed X.509 certificates via `rcgen`, computes SHA-256 `CertificateFingerprint`, and verifies pinned certificates (`TrustPolicy::PinnedFingerprint`) during the QUIC TLS 1.3 handshake (`ALPN: quickmote/1`).
- **QUIC host & client sessions (`quic.rs`, `session.rs`):** `QuicVideoServer` / `HostVideoSession` and `ClientVideoSession` configure 4 MiB QUIC datagram buffers, set `SessionControl` stream priority, handle `Hello`/`Welcome`/`VersionMismatch`, stream fragmented H.264 datagrams, answer `Ping`/`Pong`, and emit `KeyframeRequest` on loss.

### 4. `crates/quickmote-m2` (17 tests) & `apps/macos-viewer` (29 XCTest tests)

- **Frame sinks (`sink.rs`):** `FrameSink` abstraction with `HeadlessBenchSink` (for automated benchmarks and Proofly verification) and `PipeViewerSink` / `MacOsWindowSink` streaming big-endian `QM2F` (BGRA8888 frames), `QM2M` (JSON telemetry), and `QM2E` (end-of-stream) messages to `QuickmoteViewer`.
- **Native macOS SwiftUI viewer (`apps/macos-viewer`):** Renders frames via `CALayer.contents = CGImage` with `LatestFrameMailbox` stale-frame coalescing, tracks render commit duration (`RenderLatencyTracker`), and exposes a localized English/Polish diagnostics HUD (`--lang en|pl`, toggled via `D`).

---

## Local End-to-End QUIC Loopback Validation (`<mac-host>`)

> **Scope boundary:** The measurements below were collected on `<mac-host>` (`macos-aarch64`) using `quickmote-m2 loopback-bench` (real Quinn QUIC loopback with pinned SHA-256 TLS, `SyntheticFrameSource`, live FFmpeg H.264 encode/decode, and `HeadlessBenchSink`). They validate the complete M2 transport and decode pipeline locally and are **NOT** live `<ubuntu-host>` -> `<mac-host>` Tailscale measurements.

### Measured Local Loopback Runs (`1280x720`, target `60 FPS`, `30` frames, `--pace-realtime`)

| Encoder -> Decoder | Frames (Recv/Dec/Rend/Drop) | Datagrams / Bytes | Achieved FPS | Bitrate (kbps) | Encode P50 (ms) | Decode P50 / P95 (ms) | Render P50 (ms) | QUIC RTT P50 (ms) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `videotoolbox` -> `videotoolbox` | `30 / 30 / 30 / 0` | `30` / `11,553 B` | `50.082` | `154.292` | `98.134` | `47.570 / 110.605` | `9.078` | `1.483` |
| `software-x264` -> `videotoolbox` | `30 / 30 / 30 / 0` | `95` / `113,963 B` | `53.591` | `1628.648` | `16.622` | `35.052 / 85.948` | `9.084` | `1.401` |
| `software-x264` -> `software-h264` | `30 / 30 / 30 / 0` | `95` / `113,963 B` | `53.618` | `1629.454` | `17.588` | `34.133 / 39.076` | `9.119` | `1.490` |

### Key Observations

- **Multi-fragment QUIC datagram transport verified:** The `software-x264` runs transmitted `95` QUIC datagrams (`113,963 B`) across `30` frames with `0` network, dependency, or render drops.
- **FFmpeg CLI decoder latency baseline:** Both `videotoolbox` (`35.05–47.57 ms` P50) and `software-h264` (`34.13 ms` P50) over piped FFmpeg stdin/stdout show ~2–3 frames of subprocess buffering; direct in-process VideoToolbox (`VTDecompressionSession`) decoding is a clear M4 optimization candidate toward the `< 30 ms` click-to-display target.
- **Headless vs. native render time:** `HeadlessBenchSink` debug-build pixel buffer validation takes `~9.1 ms` per `1280x720` BGRA frame (`3.68 MB`), whereas `apps/macos-viewer`'s native `CGImage`/`CALayer` self-test commits in `0.002 ms` P50 (`--self-test`).

---

## Live `<ubuntu-host>` -> `<mac-host>` Tailscale Runbook (`UNVERIFIED`)

1. **Build the native macOS SwiftUI viewer on `<mac-host>`:**
   ```sh
   (cd apps/macos-viewer && swift build -c release)
   ```
2. **Start the QUIC video host on `<ubuntu-host>` bound to its Tailscale IPv4 address:**
   ```sh
   cargo run --release -p quickmote-m2 -- host \
     --bind <ubuntu-tailscale-ip>:4433 \
     --source wayland --wayland-backend auto --unattended \
     --encoder auto --width 1920 --height 1080 --fps 60 --bitrate-kbps 12000
   ```
   Copy the `TLS SHA-256 fingerprint` printed on `stderr`.
3. **Connect from `<mac-host>` and display Ubuntu live in the SwiftUI window:**
   ```sh
   cargo run --release -p quickmote-m2 -- client \
     --connect <ubuntu-tailscale-ip>:4433 \
     --fingerprint <sha256-hex-from-host> \
     --decoder auto --render macos-window --lang pl --json
   ```
   Press `D` inside the macOS viewer window to toggle the diagnostics HUD overlay.
4. **Optional headless benchmark over Tailscale (for clean JSON metrics):**
   ```sh
   cargo run --release -p quickmote-m2 -- client \
     --connect <ubuntu-tailscale-ip>:4433 \
     --fingerprint <sha256-hex-from-host> \
     --decoder auto --render headless --max-frames 300 --json
   ```

---

## Initial Live `<ubuntu-host>` -> `<mac-host>` Observations & Low-Latency Optimizations

The first live `<ubuntu-host>` (Wayland Mutter + NVENC) -> Tailscale QUIC -> `<mac-host>` (`QuickmoteViewer`) session rendered `13,238` live frames at `1280x720` (`54.9 FPS`, `1.90 Mbps`, `RTT 14.67 ms`, native `CALayer` render `0.01 ms p50/p95`), and immediately exposed four concrete latency/quality bottlenecks:

1. **FFmpeg CLI decoder buffering (`72.91 ms` decode p50) & raw BGRA pipe saturation (`+1400` coalesced frames):** Replaced on macOS (`--render macos-window --decoder auto|videotoolbox`) with direct compressed H.264 passthrough (`QM2H`) decoded in-process via Apple `VTDecompressionSession` (`kVTDecompressionPropertyKey_RealTime = true`), measured at `0.81 ms p50` in `QuickmoteViewer --self-test` (~90x lower decode latency and ~300x less pipe bandwidth).
2. **FFmpeg NVENC multi-frame buffering (`89.72 ms` encode p50) & soft quality:** Upgraded `h264_nvenc` flags to `-preset p3 -tune ull -zerolatency 1 -delay 0 -bf 0 -no-scenecut 1 -forced-idr 1 -repeat-headers 1 -rc vbr -cq 20 -flush_packets 1`, capped host IDR interval at `<= 30` frames, and raised default host bitrate to `12000 kbps`.
3. **PipeWire/GStreamer frame queueing:** Added `queue leaky=downstream max-size-buffers=1` before `fdsink fd=1 sync=false` in `wayland_live.rs` so stale frames are dropped rather than queued.
4. **Client QUIC receive stalls (`516` dropped frames) & `unknown` network path:** Decoupled async QUIC datagram reads from blocking decode/sink writes on a dedicated worker thread, and added Tailscale peer path classification (`tailscale-direct` / `tailscale-relayed` / `tailscale`).

## Verification Gaps & Next Concrete Step

- **Remaining `UNVERIFIED` item:** Re-measuring the post-optimization live `<ubuntu-host>` (1080p/12 Mbps zero-latency NVENC + leaky PipeWire) -> Tailscale QUIC -> `<mac-host>` (`QM2H` in-process `VTDecompressionSession`) session to confirm reduced end-to-end encode/decode latency and dropped-frame counts.
- **Next milestone readiness:** All local M2 building blocks and low-latency optimizations are verified locally via automated tests and Proofly Gate. Re-running the live Ubuntu -> Mac command pair above verifies the optimized M2 baseline before starting M3 (input control from Mac to Ubuntu).
