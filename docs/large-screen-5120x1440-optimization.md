# Large-Screen (`5120 × 1440`) Streaming Optimization & Benchmarks

This document captures the root-cause bottlenecks discovered when streaming ultrawide `5120 × 1440` desktop frames (7.37M pixels/frame; 29.5 MB raw BGRA8, 11.06 MB NV12) over Quickmote's Tailscale-safe QUIC pipeline, the changes implemented across media, protocol, transport, capture, and the native macOS viewer, and reproducible **before vs. after** measurements.

## Root Causes Eliminated

1. **4096-px hardware H.264 ceiling -> silent CPU fallback (`hwEnc=false`, `hwDec=false`):**
   - Both Apple Silicon VideoToolbox and NVIDIA NVENC cap hardware H.264 at 4096 pixels per axis. At `5120 × 1440`, H.264 silently fell back to software CPU encoding/decoding (`214.99 ms` keyframe encode, `21.0–31.6 ms` steady encode, `76.1–90.2 ms` tail spikes, `33.8 FPS` loopback ceiling, and `58.77 ms` P50 / `120.60 ms` P95 click-to-display latency — failing all MVP latency targets).
   - **Fix:** Automatically select hardware **HEVC (`Codec::Hevc` / `hvc1` / `nvh265enc`)** whenever `width > 4096 || height > 4096` across `NativeVideoToolboxEncoder::new_auto`, `NativeVideoToolboxDecoder`, Linux Wayland direct GStreamer capture (`nvh265enc`/`vah265enc` + `h265parse`), `QM2H` pipe passthrough (`PIPE_H264_FLAG_HEVC = 0x02`), and the macOS SwiftUI viewer (`VideoToolboxH264Decoder` via `CMVideoFormatDescriptionCreateFromHEVCParameterSets` into zero-copy `IOSurface`).
2. **User-space `tokio::time::sleep(250 µs)` every 24 datagrams & per-datagram sleep allocation:**
   - `HostVideoSession::send_video_packet_paced` slept 250 µs every 24 fragments. On Tokio's 1 ms timer wheel, each sleep actually stalled `1.3–1.8 ms`. Never triggered at 720p (`<= 24` fragments), a `5120 × 1440` frame spanning `250–1,650` Tailscale-safe 1,150-byte FEC datagrams stalled by `15–100+ ms` per frame. Meanwhile `ClientVideoSession::recv_next_frame` allocated and dropped a new `tokio::time::sleep` on every datagram, and Quinn's default BBR `initial_window` started at 12 KiB.
   - **Fix:** Remove user-space fragment sleeps in favor of Quinn's native BBR pacing + `send_datagram_wait` with cooperative `yield_now()` every 64 datagrams; configure `DATAGRAM_SEND_BUFFER_BYTES = 2 MiB` and `BbrConfig::initial_window(512 KiB)` while strictly preserving `TAILSCALE_SAFE_QUIC_MTU = 1200` and `TAILSCALE_SAFE_DATAGRAM_BYTES = 1150`; pin and reuse a single `tokio::time::Sleep` inside `recv_next_frame`.
3. **Protocol Annex-B, FEC XOR, and reassembler scan overhead on multi-hundred-fragment frames:**
   - Byte-by-byte Annex-B scanning, per-group Vec allocations during XOR FEC generation/recovery, and linear reassembler expiry scans on every datagram added avoidable CPU overhead when processing thousands of fragments per second.
   - **Fix:** Vectorizable zero-byte Annex-B scanner + zero-allocation `contains_keyframe`/`contains_parameter_sets` (H.264 & HEVC), `u64` word-chunked XOR FEC with scratch buffer reuse, and an `O(1)` `earliest_expiry_us` cache in `FrameReassembler`.
4. **Per-frame 29.5 MB memory churn, unpooled pixel buffers, and BGRA conversion:**
   - `NativeVideoToolboxEncoder` allocated a fresh `CVPixelBuffer` every frame without an `IOSurface` pool, `NativeVideoToolboxDecoder` zero-filled 29.5 MB buffers before copying, `loopback-bench` and `click-latency-bench` copied 29.5 MB BGRA instead of 11.06 MB NV12, `HeadlessBenchSink::present` scanned 29.5 MB byte-by-byte, and `quality.rs` allocated two 59 MB `Vec<f64>`s and executed 14.7M `libm hypot()` calls.
   - **Fix:** Use `VTCompressionSessionGetPixelBufferPool` with `IOSurface`-backed `CVPixelBuffer`s, bulk stride-matched `memcpy`, `PrioritizeEncodingSpeedOverQuality` + single-pass hardware CBR for HEVC, zero-fill-free decoder output buffers, NV12 frame sources for even dimensions, `u64`-chunked `HeadlessBenchSink`, compact `f32` luma + hardware `fsqrt` in `compare_frame_quality`, and zero-allocation integer Rec.709 streaming in `estimate_frame_motion`.

## Reproducible Before vs. After Benchmarks (`5120 × 1440`)

All measurements below were captured on Apple Silicon (`macos-aarch64`, release builds) comparing clean pre-optimization baseline commit `51e9f55` ("Before") against the optimized workspace ("After") using identical inputs and flags.

### End-to-End `quickmote-m2` CLI Benchmarks (`5120 × 1440 @ 60 FPS`)

| Benchmark & Metric | Before (`51e9f55`, H.264 CPU fallback) | After (Hardware HEVC + Paced QUIC) | Speedup / Outcome |
| --- | ---: | ---: | --- |
| `loopback-bench` codec & HW acceleration | `h264` (`hwEnc=false`, `hwDec=false`) | `hevc` (`hwEnc=true`, `hwDec=true`) | 100% Apple Media Engine HW |
| `loopback-bench` achieved FPS (30 frames) | `33.835 FPS` (`886.66 ms`) | `88.758 FPS` (`338.00 ms`) | **2.62× faster** (`>= 60 FPS`) |
| `loopback-bench` encode latency P50 / P95 / max | `21.007 / 76.138 / 90.244 ms` | `9.108 / 9.922 / 27.482 ms` | **2.31× P50**, **7.67× P95** |
| `loopback-bench` decode latency P50 / P95 | `5.019 / 79.247 ms` | `2.133 / 2.712 ms` | **2.35× P50**, **29.2× P95** |
| `loopback-bench` headless render P50 | `0.428 ms` | `0.179 ms` | **2.39× faster** |
| `click-latency-bench` P50 (`--pace-realtime`) | `58.770 ms` (FAIL `< 30 ms`) | `16.486 ms` (`15.06–16.97 ms` over 5 runs, PASS `< 30 ms`) | **3.56× faster** |
| `click-latency-bench` P95 / P99 (`--pace-realtime`) | `120.596 / 120.596 ms` (FAIL) | `16.966 / 16.966 ms` (`16.74–27.87 ms` over 5 runs, PASS) | **7.11× faster** |
| `click-latency-bench` longest freeze | `88.456 ms` | `16.989 ms` (`16.80–19.31 ms` over 5 runs) | **5.21× shorter** |
| `click-latency-bench` MVP target verdict | `meets_all = false` | `meets_all = true` | FAIL -> **PASS** |
| `m4-matrix-bench` clean baseline click P50 / P95 | `57.858 / 116.062 ms` (FAIL) | `17.969 / 29.715 ms` (PASS) | **3.22× P50**, **3.91× P95** |
| `m4-matrix-bench` clean baseline longest freeze | `85.579 ms` | `19.121 ms` | **4.48× shorter** |

### Component Microbenchmarks (`5120 × 1440`, Release Build)

| Workload (`5120 × 1440`) | Before (`51e9f55`) | After | Speedup |
| --- | ---: | ---: | --- |
| QUIC `send_video_packet_paced -> recv_next_frame` (20 large frames: 1×500 KB + 19×250 KB, 5,415 Tailscale-safe 1,150 B FEC datagrams) | `307.20 ms` (`15.36 ms/f`, `65.1 FPS`) | `74.82 ms` (`3.74 ms/f`, `267.3 FPS`, 20/20 recvd, 0 drops) | **4.11× faster** |
| `fragment_encoded_packet_with_fec` (5,415 datagrams) | `2.89 ms` (`0.145 ms/frame`) | `1.09 ms` (`0.055 ms/frame`) | **2.65× faster** |
| `FrameReassembler::push_datagram` (5,415 datagrams) | `0.89 ms` (`0.045 ms/frame`) | `0.74 ms` (`0.037 ms/frame`) | **1.20× faster** |
| High-detail text desktop keyframe encode (`generate_text_sharpness_test_frame`, BGRA) | `214.99 ms` (`2,174 KB`, H.264 CPU) | `71.27 ms` (`1,460 KB`, HEVC HW) | **3.02× faster** (33% smaller) |
| High-detail text desktop steady encode mean (BGRA, 11 P-frames) | `31.61 ms` (H.264 CPU) | `13.60 ms` (HEVC HW) | **2.32× faster** |
| `estimate_frame_motion` (`5120 × 1440` BGRA) | `16.84 ms` | `2.02 ms` (zero alloc) | **8.34× faster** |
| `compare_frame_quality` (`5120 × 1440` BGRA) | `74.73 ms` | `45.65 ms` | **1.64× faster** |

## Commands to Reproduce

```sh
cargo build --release -p quickmote-m2

# 5120x1440 60 FPS loopback throughput benchmark
./target/release/quickmote-m2 loopback-bench --width 5120 --height 1440 --fps 60 --frames 30 --encoder auto --decoder auto --json

# 5120x1440 real-time paced click-to-display latency benchmark
./target/release/quickmote-m2 click-latency-bench --width 5120 --height 1440 --fps 60 --clicks 5 --encoder auto --decoder auto --pace-realtime --json

# 5120x1440 4-scenario impairment & quality matrix benchmark
./target/release/quickmote-m2 m4-matrix-bench --width 5120 --height 1440 --fps 60 --clicks 5 --encoder auto --decoder auto --pace-realtime --json

# Proofly verification (targeted check or full local Gate)
proofly run --only large-screen-verify
proofly run
```

## Verification Status & Honest `UNVERIFIED` Boundaries

- **Verified locally on macOS (`macos-aarch64`):** Hardware HEVC VideoToolbox encode/decode at `5120 × 1440`, zero-copy `IOSurface` decode in `apps/macos-viewer` (`QuickmoteViewerTests`), Tailscale-safe 1200-byte MTU / 1150-byte FEC QUIC large-frame streaming, `loopback-bench` (`>= 60 FPS`), `click-latency-bench` (all MVP targets met), `quality.rs` / `sink.rs` / `wayland_encoded` unit & integration suites, and Proofly's `large-screen-verify` check.
- **`UNVERIFIED` on non-Linux hosts:** Live Ubuntu Wayland PipeWire-to-NVENC HEVC (`nvh265enc` + `h265parse`) streaming from `<ubuntu-host>` to `<mac-host>` over Tailscale at `5120 × 1440` has verified GStreamer pipeline construction and Python bridge syntax (`ast.parse`) locally, while live GPU execution on the Ubuntu host remains `UNVERIFIED` until run on `<ubuntu-host>`.
