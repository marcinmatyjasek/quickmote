# Benchmark reference

These are historical samples. Use the [commands in the README](../README.md#commands) to measure the current build. Loopback excludes the physical display, input devices and network path.

## Test conditions

- Mac running macOS on an M4 Pro with FileVault enabled and a 5120 × 1440 display. Screen Recording and Accessibility were granted to the test process.
- Ubuntu 26.04.1 on GNOME Wayland with an RTX 4070 Laptop GPU. The initial direct Tailscale path had 20–23 ms RTT over three probes. RTT varied during later tests.

## Host capture

| Scenario | Observation |
| --- | --- |
| Active desktop | Ubuntu NVENC encoded 60/60 H.264 frames at 720p. macOS ScreenCaptureKit capture P50 was 1.479 ms at 2560 × 1440. |
| Reconnect without a display picker | Succeeded on both hosts with an active session. |
| Headless | UNVERIFIED without a monitor. |
| Locked screen | UNVERIFIED for remote unlock. |
| No signed-in user or post-reboot login | UNVERIFIED. FileVault pre-boot unlock requires local intervention. |

## Mac loopback

| Workload | Result |
| --- | --- |
| 720p H.264 over QUIC, FFmpeg VideoToolbox pipes | 30/30 frames rendered at 50.082 FPS |
| 720p click latency, 10 clicks, paced at 60 Hz | P50 of 182.416 ms with FFmpeg pipes and 15.009 ms with in-process VideoToolbox |
| 1440p H.264, release build, 8 clicks, paced at 60 Hz | 60.64 FPS, zero drops, 92.366 ms to first decoded frame, 16.610 ms click P50, 73 MB RSS |

The comparison above used the same Mac. A matched RustDesk comparison and physical click-to-photon latency remain UNVERIFIED.

## Ultrawide loopback

Apple Silicon release builds at 5120 × 1440. The baseline was commit `51e9f55`. The two builds also differed in transport and pixel processing, so the timings do not isolate codec effects.

| Workload | Software H.264 | Hardware HEVC |
| --- | ---: | ---: |
| 30 frames, unpaced | 33.835 FPS | 88.758 FPS |
| Click P50, paced at 60 Hz | 58.770 ms | 16.486 ms |
| Click P95, paced at 60 Hz | 120.596 ms | 16.966 ms |
| QUIC transport only, 20 frames, 5,415 datagrams | 307.20 ms | 74.82 ms |

Run `proofly trial large-screen-verify` on macOS to repeat the hardware checks. Cross-host performance at this resolution remains UNVERIFIED.

## Ubuntu host to Mac viewer

Direct Tailscale, 1920 × 1200 at 60 Hz, NVENC HEVC and VideoToolbox. Five alternating pairs of 30 clicks measured the time from sending input to decoding a color change in a GTK window. With shorter idle probes, median P50/P95/P99 fell from 76.14/122.64/124.98 ms to 34.08/38.64/71.40 ms. Both builds confirmed 150/150 clicks. P50 missed the 30 ms target.

Across 15 paired viewer starts, queue drops occurred in 13 baseline sessions and zero with the startup allowance. In the five longer pairs the longest render interval fell from 1,922 to 118 ms, but median P99 rose from 40.69 to 42.34 ms.

Reverse streaming, cross-host clipboard and reconnect, and OS-level display and lock restoration remain UNVERIFIED. The session lifecycle tests use a simulated host backend.
