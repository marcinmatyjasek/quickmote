# Milestone M4 — Latency Optimization, Visual Quality, Network Adaptation & RustDesk Comparison

This document records Milestone M4's in-process hardware latency optimization, objective visual quality and text-sharpness metrics, adaptive bitrate/FPS control, isolated network impairment matrix (packet loss + XOR FEC, reduced bandwidth, and concurrent throttled bulk transfer), local `<mac-host>` measurements, the reproducible `<ubuntu-host>` -> `<mac-host>` Quickmote vs RustDesk comparison runbook, and remaining `UNVERIFIED` live gaps.

All host-identifying details, personal home paths, device IDs, and tailnet addresses are intentionally omitted.

---

## Scope & Status Summary

| Area | Status | Summary |
| --- | --- | --- |
| **In-process Apple VideoToolbox (`quickmote-media::videotoolbox` + `quickmote-m2`)** | **Implemented & Verified Locally** | Direct `VTCompressionSession` / `VTDecompressionSession` FFI (`NativeVideoToolboxEncoder`, `NativeVideoToolboxDecoder`) wired into `quickmote-m2` (`Auto` and `VideoToolbox` on macOS, with FFmpeg fallback), eliminating subprocess frame buffering. |
| **Objective quality & text sharpness (`quickmote-media::quality`)** | **Implemented & Verified Locally** | Pure-Rust Rec.709 `PSNR`, windowed 8x8 `SSIM`, Sobel text sharpness (`sharpness_ratio`, `edge_contrast_retention`), `QualityComparabilityThresholds`, `generate_text_sharpness_test_frame`, and `estimate_frame_motion`. |
| **Adaptive quality & FPS accounting (`quickmote-media::adaptive`)** | **Implemented & Verified Locally** | `AdaptiveQualityController` (`Normal`, `MotionSmooth`, `StillSharpnessRestore` with `request_sharp_refresh`, `CongestionBackoff`) and `FrameRateAccounting` separating intentional FPS step-downs from unintended frame loss (`0.0%` false drops). |
| **Isolated network impairments & bulk throttling (`quickmote-transport::impairment`)** | **Implemented & Verified Locally** | `ImpairedDatagramShaper` (packet loss isolated from token-bucket bandwidth shaping), `HostVideoSession::send_video_packet_impaired`, `open_bulk_transfer_stream()` (`TrafficClass::FileTransfer`), and AIMD `BulkTransferThrottle`. |
| **M4 matrix harness & RustDesk evaluator (`quickmote-m2` + `scripts/rustdesk-latency-bench.py`)** | **Implemented & Verified Locally** | `m4-matrix-bench` (4 isolated Quinn QUIC loopback scenarios), `compare-rustdesk` (evaluates condition parity, `<= 0.50x` relative reduction, `< 30 / < 50 / < 80 ms` absolute ceilings, and visual quality comparability), and stdlib Python helper. |
| **Local `<mac-host>` M3 -> M4 latency optimization & matrix validation** | **Verified Locally** | 720p60 VideoToolbox click-to-display P50 cut from `182.416 ms` (M3 FFmpeg pipes) to `15.009 ms` (M4 in-process VideoToolbox) — **12.2x faster (-91.8%)** — and 1440p60 MVP resolution reaches `16.355 ms` P50 / `31.596 ms` P95/P99, meeting all absolute MVP targets (`< 30 / < 50 / < 80 ms`). |
| **Live `<ubuntu-host>` -> `<mac-host>` Tailscale Quickmote vs RustDesk comparison** | **`UNVERIFIED`** | Head-to-head live Tailscale measurements comparing Quickmote against RustDesk under identical desktop content and settings have not yet been executed across both machines and remain `UNVERIFIED`. |
| **Physical end-to-end click-to-photon measurement (high-speed camera)** | **`UNVERIFIED`** | Independent physical latency verification (capturing mouse switch actuation to monitor pixel flip with a high-speed camera) remains `UNVERIFIED` until recorded on both machines. |

---

## Before / After Optimization: M3 FFmpeg Pipes vs M4 In-Process VideoToolbox (`<mac-host>`)

> **Scope boundary:** Measured locally on `<mac-host>` (`macos-aarch64`) with `cargo run --release -p quickmote-m2 -- click-latency-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json` over Quinn QUIC loopback with pinned SHA-256 TLS. Software click-to-display measurements use a single client monotonic clock and exclude physical mouse debounce and panel scan-out latency.

| Build / Pipeline (`10` clicks, `--pace-realtime`) | Clicks (Det / TO) | Min (ms) | Mean (ms) | P50 (ms) | P95 (ms) | P99 (ms) | Max (ms) | Longest Freeze (ms) | MVP Targets (`<30/<50/<80 ms`) |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| **M3 baseline (`1280x720@60fps`)** (`videotoolbox` -> `videotoolbox`, FFmpeg subprocess pipes) | `10 / 0` | `178.949` | `182.989` | `182.416` | `186.899` | `186.899` | `186.899` | `21.241` | `false` (missed P50/P95/P99) |
| **M4 optimized (`1280x720@60fps`)** (`videotoolbox` -> `videotoolbox`, in-process Apple VideoToolbox) | `10 / 0` | `8.827` | `16.202` | **`15.009`** | **`24.324`** | **`24.324`** | `24.324` | `24.353` | **`true` (`meets_all = true`)** |
| **Delta (`1280x720@60fps`, M3 -> M4)** | unchanged | `-170.122 ms` | `-166.787 ms` | **`-167.407 ms` (-91.8%, 12.2x faster)** | **`-162.575 ms` (-87.0%)** | **`-162.575 ms` (-87.0%)** | `-162.575 ms` | `+3.112 ms` | FAIL -> **PASS** |
| **M4 optimized (`2560x1440@60fps` MVP target)** (`videotoolbox` -> `videotoolbox`, in-process Apple VideoToolbox) | `10 / 0` | `14.324` | `18.742` | **`16.355`** | **`31.596`** | **`31.596`** | `31.596` | `23.287` | **`true` (`meets_all = true`)** |

Replacing FFmpeg stdin/stdout subprocess pipes with direct in-process `VTCompressionSession` (`MaxFrameDelayCount = 0`, `AllowFrameReordering = false`, `RealTime = true`) and `VTDecompressionSession` eliminates ~10 frames of subprocess buffering, placing real H.264 hardware encode + QUIC transport + hardware decode P50 latency (`15.009 ms` at 720p60 and `16.355 ms` at 1440p60) right around one 60 FPS frame interval (`16.67 ms`) with all M3 functional checks passing (`scroll`, Polish UTF-8, `Cmd`->`Ctrl`, terminal `Ctrl` preservation).

---

## M4 Isolated 4-Scenario Matrix Results (`<mac-host>`)

Measured locally on `<mac-host>` (`macos-aarch64`) with `cargo run --release -p quickmote-m2 -- m4-matrix-bench --encoder videotoolbox --decoder videotoolbox --width 1280 --height 720 --fps 60 --clicks 10 --pace-realtime --json`:

| Scenario | Isolation Settings | Key Measured Metrics | Outcome |
| --- | --- | --- | --- |
| **1. `clean_baseline`** | `0.0%` loss, unlimited bandwidth, `6000 kbps`, `1280x720@60fps` | Click latency: `min 13.732 ms`, `mean 17.748 ms`, **`P50 16.594 ms`**, **`P95/P99 26.691 ms`**, `freeze 21.143 ms` (`10/10` detected, `0` timeouts). Text quality: **`PSNR 33.969 dB`**, **`SSIM 0.998`**, `sharpness_ratio 1.012`, `edge_contrast_retention 0.974`. Live encode/decode motion->still: `motion_mode_entered=true`, `still_sharpness_restored=true`, `sharp_refresh_requested=true` (`peak_motion 0.017`). `unintended_drop_rate_pct 0.000%`. | **PASS** (local) |
| **2. `packet_loss_isolated`** | Unlimited bandwidth (`None`); (a) 1-fragment deterministic drop w/ `VIDEO_FEC`; (b) `3.0%` stochastic loss | (a) XOR FEC: **`12/12` frames recovered**, **`0` dropped**. (b) Stochastic loss: `effective_loss_pct 3.137%` (`8/255` datagrams dropped), `41` frames delivered, `23` dropped, `2` PLI keyframe requests handled, live closed-loop ABR backed off **`6000 -> 2922 kbps`** (`congestion-backoff`). | **PASS** (local) |
| **3. `reduced_bandwidth_isolated`** | `0.0%` packet loss, `2500 kbps` egress token-bucket cap | **`0/108` datagrams dropped**, `total_pacing_wait_ms 339.300 ms`, `18/18` frames delivered. Live closed-loop ABR adapted **`6000 -> 1806 kbps`** (`<= 2500 kbps`, `adapted_fps 34`). Constrained text quality: `PSNR 30.845 dB`, `SSIM 0.995`, `sharpness_ratio 1.008`, `edge_contrast_retention 0.952`. Intentional FPS accounting (`1` adapted interval, `13.832` intentionally omitted frames, `0` unintended drops): **`unintended_drop_rate_pct 0.000%`** (`adapted_delivery_ratio 0.995`). | **PASS** (local) |
| **4. `concurrent_bulk_transfer`** | `512 KiB` `FileTransfer` stream concurrent with channel-1 pointer datagrams & priority-30 `InputEvents` | `bulk_bytes_transferred 524,288`, live RTT/input-driven `BulkTransferThrottle` stepped down **`50000 -> 6250 kbps`** (`throttle_events 3`). Interactive input under bulk load: **`20/20` events delivered (`0` lost)**, `19/20` pointer datagrams received, **`input_latency_p50 0.091 ms`**, **`input_latency_p95 0.185 ms`**. | **PASS** (local) |

---

## Reproducible Live `<ubuntu-host>` -> `<mac-host>` Quickmote vs RustDesk Runbook (`UNVERIFIED`)

To evaluate Quickmote's primary performance target honestly (**cut RustDesk's median click-to-display latency in half at comparable visual quality AND meet absolute MVP targets `< 30 ms` P50 / `< 50 ms` P95 / `< 80 ms` P99**), run both tools sequentially under identical conditions over the same Tailscale direct path:

### 1. Prepare Identical Test Conditions
- Confirm a direct Tailscale path (`tailscale status --json`) between `<ubuntu-host>` and `<mac-host>` (zero DERP relay).
- Keep the same display resolution (e.g., `1280x720` or `1920x1080`), frame rate (`60 fps`), and desktop workload (`scripts/click-latency-target.py` plus crisp editor/terminal text windows) for both runs.

### 2. Measure Quickmote over Tailscale
1. On `<ubuntu-host>`, launch `python3 scripts/click-latency-target.py` and start the Quickmote host:
   ```sh
   cargo run --release -p quickmote-m2 -- host \
     --bind <ubuntu-tailscale-ip>:4433 \
     --source wayland --wayland-backend auto --unattended \
     --input auto --input-backend auto \
     --encoder auto --width 1280 --height 720 --fps 60 --bitrate-kbps 6000
   ```
2. On `<mac-host>`, run `click-latency-bench` and save sanitized JSON output:
   ```sh
   cargo run --release -p quickmote-m2 -- click-latency-bench \
     --connect <ubuntu-tailscale-ip>:4433 \
     --fingerprint <sha256-hex> \
     --clicks 20 --json > /tmp/quickmote-live.json
   ```

### 3. Record RustDesk Configuration & Latency Separately
1. Connect RustDesk from `<mac-host>` to `<ubuntu-host>` over the same Tailscale direct path and record its exact active settings (`app_version`, `codec`, `quality_mode`, `hardware_encode`, `hardware_decode`, `width`, `height`, `fps`) against the same `scripts/click-latency-target.py` target and text-sharpness reference.
2. Generate a clean `RustDeskMeasurement` JSON file using either the Rust CLI template or the Python helper:
   ```sh
   cargo run --release -p quickmote-m2 -- compare-rustdesk --template > /tmp/rustdesk-live.json
   # Or compute P50/P95/P99 directly from recorded click samples in milliseconds:
   python3 scripts/rustdesk-latency-bench.py \
     --app-version <ver> --codec h264 --quality-mode balanced \
     --network-path tailscale-direct --width 1280 --height 720 --fps 60 \
     --samples "45.2,48.1,44.7,..." \
     --psnr-db 34.0 --ssim 0.99 --sharpness-ratio 0.98 \
     --output /tmp/rustdesk-live.json
   ```

### 4. Evaluate Head-to-Head Verdict
```sh
cargo run --release -p quickmote-m2 -- compare-rustdesk \
  --quickmote /tmp/quickmote-live.json \
  --rustdesk /tmp/rustdesk-live.json \
  --json
```
The evaluator checks condition parity (`width`, `height`, `fps`, `network_path`), relative median latency (`median_latency_ratio <= 0.50`), absolute MVP ceilings (`P50 < 30 ms`, `P95 < 50 ms`, `P99 < 80 ms`), longest-freeze delta (`longest_freeze_delta_ms`), and objective quality comparability (`PSNR`, `SSIM`, `sharpness_ratio`):
- `PASS`: Identical conditions, `<= 0.50x` RustDesk P50, all absolute latency targets met, AND visual quality verified comparable on both sides.
- `LATENCY_PASS_QUALITY_UNVERIFIED`: Identical conditions and all latency targets met, but objective visual quality was not supplied on both sides (so comparable quality remains unverified).
- `RELATIVE_ONLY_MISSES_ABSOLUTE`: Halved RustDesk's median latency (e.g., `80 ms -> 40 ms`), but missed an absolute MVP ceiling (`< 30 / < 50 / < 80 ms`).
- `QUALITY_NOT_COMPARABLE`: Latency targets passed, but objective visual quality or text sharpness regressed past comparability thresholds.
- `CONDITIONS_MISMATCH`: Resolution, FPS, or network path differed between Quickmote and RustDesk runs.
- `FAIL`: Identical conditions, but missed the `<= 0.50x` relative median latency target.

### 5. Independent Physical Latency Measurement (`UNVERIFIED`)
Software click-to-display benchmarks intentionally exclude physical mouse switch debounce and physical monitor scan-out latency. To validate real click-to-photon latency independently, film the physical mouse button press (or LED trigger) and `<mac-host>` display simultaneously at `>= 240 fps` (e.g., smartphone slow-motion video), count frames from physical click actuation to `scripts/click-latency-target.py` color flip for both Quickmote and RustDesk (`frame_count * 1000 / camera_fps`), and record those physical samples alongside the software reports.

---

## Verification Gaps & Next Concrete Step

- **Remaining `UNVERIFIED` items & follow-up integration notes:**
  1. Live `<ubuntu-host>` -> `<mac-host>` Tailscale direct Quickmote vs RustDesk head-to-head benchmark (click-to-display latency and matched-content text sharpness quality).
  2. Independent physical high-speed camera click-to-photon verification for both Quickmote and RustDesk.
  3. Live `quickmote-m2 host` interactive session wiring of `AdaptiveQualityController` / `BulkTransferThrottle` and direct in-process Linux NVENC/VA-API encoding (Linux live capture currently uses the single-process PipeWire-to-NVENC/VA-API GStreamer `QMEH` bridge; `AdaptiveQualityController` and `BulkTransferThrottle` are verified in unit tests and `m4-matrix-bench` closed-loop QUIC runs and ready to wire into the M5/M6 production host control loop).
- **Next concrete step:** Execute the live Tailscale runbook above on `<ubuntu-host>` and `<mac-host>`, run `quickmote-m2 compare-rustdesk`, and record the resulting sanitized JSON verdicts before advancing to Milestone M5.
