# Milestone M6 — Complete MVP Verification Report

This document records the architecture, CLI surface, live Quinn QUIC loopback measurements, MVP requirement audit, and honest `UNVERIFIED` gaps for Quickmote **Milestone M6 (Complete MVP)**.

## Scope & Architecture

Milestone M6 integrates the end-to-end MVP lifecycle on top of Milestones M0–M5 across four crates:

- **`crates/quickmote-protocol`:** Added `ClipboardMessage::TextUpdate` (UTF-8 text up to 1 MiB, length-prefixed framing on `TrafficClass::Clipboard` priority `10`) and session-management `ControlMessage::{SessionCancel, AccessDenied, PermissionUpdate}`.
- **`crates/quickmote-transport`:** Added persistent mutual-TLS identity loading (`EphemeralIdentity::from_der`), server `ClientAuthPolicy`, `QuicVideoServer::bind_with_identity`, session-layer peer authorization (`accept_session_with_authorizer`), `HostVideoSession::{peer_fingerprint, clipboard_enabled, accept_clipboard_channel, send_access_denied, send_permission_update}`, `ClientVideoSession::{connect_with_identity, clipboard_enabled, open_clipboard_channel, send_session_cancel, latest_permissions_bits}`, and bidirectional `ClipboardChannel`.
- **`crates/quickmote-mvp`:** Implements persistent (`0700`/`0600`) and portable ephemeral (`PortableEphemeral`, zero disk writes) X.509 device identities, single-use 5-minute pairing codes (`PairingManager`) with `quickmote://pair?...` QR payloads and symmetric 6-digit confirmation codes, file-backed `TrustStore` with per-device `DevicePermissions` and instant revocation, `tailscale status --json` peer discovery & deduplicated `DeviceCatalog`, 2-minute client `ReconnectController` with immediate cancel, `HostLifecycleManager` pre-session display-layout/lock snapshot & restoration, bidirectional `ClipboardSyncEngine` with SHA-256 content-hash & origin loop prevention, and MVP performance/resource evaluators.
- **`crates/quickmote-m2`:** Exposes the full MVP CLI (`devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`), wires persistent mutual-TLS identity, trust-store authorization, `HostLifecycleManager`, `SessionCancel`, mid-session auto-reconnection, and live `ClipboardChannel` sync into `host` (`--config-dir`/`--require-trust`), `connect`, and `disconnect`, and provides the live end-to-end `verify-mvp` runner.

## Live `verify-mvp` Measurements (Release Build, `macos-aarch64`)

Measured with `cargo build --release -p quickmote-m2` on `macos-aarch64` using hardware-accelerated in-process Apple VideoToolbox (`h264` / `videotoolbox` -> `videotoolbox`) over Quinn QUIC loopback (`--fps 60 --clicks 8 --pace-realtime --json`):

### Functional Suites (Live Quinn QUIC Loopback)

| Suite | Result | Verified Behaviors |
| --- | --- | --- |
| `trust_and_pairing` | **PASS** | Persistent host/client fingerprint stability across reload; portable ephemeral mode writes zero files; single-use 5-min pairing code + QR URI round-trip + replay rejection; symmetric 6-digit confirmation code; mutual-TLS full-permission session (`peer_fingerprint` verified, input + clipboard enabled); `view_only` strips `INPUT_CONTROL` & `CLIPBOARD_TEXT`; revoked & unpaired clients rejected with `TransportError::AccessDenied` |
| `reconnect_and_restore` | **PASS** | Disconnect + live QUIC reconnect within 120s grace window resumes without restoring layout or relocking screen; live `ControlMessage::SessionCancel` immediately restores pre-session display layout and relocks screen with `preserved_apps=true` and `kept_user_signed_in=true`; 120s disconnect timeout restores without cancel; `ReconnectController::cancel()` immediately halts retries |
| `clipboard_sync` | **PASS** | Bidirectional UTF-8 text sync over live QUIC `ClipboardChannel` (stream priority `10`) with Polish diacritics (`"Quickmote MVP: zażółć gęślą jaźń"` client→host and `"Host reply: ĄĆĘŁŃÓŚŹŻ"` host→client); zero echo loop on both peers |
| `bidirectional_readiness` | **PASS** | Mac→Ubuntu (`Cmd+C` → `Ctrl+C`, Polish `ą`/`ł`), Ubuntu→Mac (`Ctrl+C` → `Cmd+C`, Polish `ą`/`ł`), and native macOS SwiftUI / Linux GTK4 viewer EN/PL localization availability |

### Performance & Resource Measurements vs MVP Targets

| Metric | MVP Target | Observed 720p60 (`1280×720`) | Observed 1440p60 (`2560×1440`) | Status (1440p60) |
| --- | --- | ---: | ---: | --- |
| Resolution | `>= 2560×1440` | `1280×720` | `2560×1440` | **PASS** |
| Frame rate during motion | `>= 60.00 FPS` | `60.95 FPS` | `60.64 FPS` | **PASS** |
| Click-to-display latency (P50) | `< 30.00 ms` | `14.287 ms` | `16.610 ms` | **PASS** |
| Click-to-display latency (P95) | `< 50.00 ms` | `22.584 ms` | `27.606 ms` | **PASS** |
| Click-to-display latency (P99) | `< 80.00 ms` | `22.584 ms` | `27.606 ms` | **PASS** |
| Click probe timeouts | `0` | `0` | `0` | **PASS** |
| Time to usable desktop | `< 1000.00 ms` | `82.088 ms` | `92.366 ms` | **PASS** |
| Dropped frames | `< 1.00 %` | `0.00 %` | `0.00 %` | **PASS** |
| 1440p session RAM (Process RSS) | `< 250.00 MB` | `47.91 MB` (720p RSS) | `73.00 MB` | **PASS** |
| Installed binary size (`quickmote-m2`) | `< 50.00 MB` | `7.29 MB` | `7.29 MB` | **PASS** |
| Background idle RAM / CPU | `< 30 MB`, `< 0.1%` | unmeasured | unmeasured | **UNVERIFIED** |
| Main window idle RAM / open time | `< 80 MB`, `< 300 ms` | unmeasured | unmeasured | **UNVERIFIED** |
| 1440p60 HW session CPU (% of 1 core) | `< 10.00 %` | unmeasured | unmeasured | **UNVERIFIED** |
| Median latency vs RustDesk | `<= 0.5x RustDesk` | unmeasured | unmeasured | **UNVERIFIED** |

## Motion and scene changes over a constrained link

The host can have free space in its QUIC send buffer while a downstream queue drops part of a large frame. Losing that frame can also block the following deltas until recovery. After a burst or repeated losses, the host now spaces groups of datagrams across part of one frame interval. It gradually returns to normal pacing as losses subside.

Run `cargo run --release -p quickmote-transport --example motion_link -- 40 16 360` to replay the local experiment. The arguments select the forward rate in Mbps, queue depth in full packets and number of frames. A loopback relay adds 25 ms base RTT. The real QUIC sender and receiver process synthetic payloads at 60 Hz with 22 KB deltas and 60 KB scene changes. The test excludes capture, codec work, adaptive bitrate and presentation.

Five alternating runs per build compared the same replay against `a7aa7eb`. The timing rows are medians across the five runs. Inter-frame percentiles exclude startup. The longest interruption includes any time left without a frame at the end of the replay.

| Transport measurement | Before | With burst pacing |
| --- | ---: | ---: |
| Frames delivered across all runs | 1,412 / 1,800 | 1,800 / 1,800 |
| Inter-frame gap P95 | 60.4 ms | 18.0 ms |
| Inter-frame gap P99 | 79.0 ms | 26.1 ms |
| Longest interruption per run | 270.8 ms | 58.0 ms |
| Interruptions over 100 ms across all runs | 10 | 0 |

One baseline run stopped delivering frames for the final 5.2 seconds. With pacing, a separate 30 Mbps / 12-packet run still lost 10 of 360 frames and took 230 ms to deliver the first frame. Both builds delivered all 360 frames on an 80 Mbps / 128-packet control run. Wall-clock results vary with scheduling.

The local relay cannot establish smooth playback in the native viewer. The [live Ubuntu-to-Mac comparison](#live-ubuntu-to-mac-comparison) below includes separate decode and native render measurements.

## Low-RTT recovery, startup pacing and diagnostics

The viewer sets the reordering grace period to a quarter of the smoothed RTT, bounded to 4–10 ms. For a missing tail with a newer frame already in flight, it still uses half that period. The existing per-fragment retry limits, expiry checks, FEC and keyframe rules still apply. The 4 ms lower bound allows two normal 2 ms sender batches to arrive. On paths with at least 4 ms RTT, the host spaces the first large frame before it has loss feedback. It probes larger bursts on ordinary frames for up to 640 ms. Repeated losses reduce the target to six packets per batch for 250 ms, subject to the frame budget. The burst schedule adds at most seven waits within a frame. QUIC backpressure and the separate WAN policy still apply.

### Local comparison with `b8d829e`

Five pairs of release runs per profile alternated which build ran first. Both used the same extended `motion_link` workload, with 360 frames per run at 60 Hz. The local relay carries real QUIC traffic with synthetic 1920 × 1200 HEVC payloads. No real encoder, decoder, display, ABR or Tailscale path participates. Each cell shows baseline → updated. Frame and stall counts are totals across 1,800 frames per build. Times are medians of the five per-run measurements in ms. Frame gaps exclude startup, and the longest gap and stall count include any undelivered tail.

| Mbps / queue packets / base RTT (ms) | Delivered | First frame | P95 gap | P99 gap | Longest gap | Gaps >100 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 80 / 128 / 8 / paired loss | 1,800 → 1,800 | 12.6 → 21.1 | 33.8 → 27.2 | 35.2 → 28.3 | 36.2 → 29.0 | 0 → 0 |
| 40 / 12 / 8 | 1,769 → 1,800 | 103.5 → 21.3 | 18.1 → 18.6 | 27.1 → 26.9 | 40.2 → 27.1 | 1 → 0 |
| 30 / 12 / 25 | 1,750 → 1,800 | 230.6 → 62.5 | 17.5 → 18.0 | 62.3 → 57.9 | 65.0 → 59.2 | 0 → 0 |
| 40 / 16 / 25 | 1,790 → 1,800 | 90.2 → 29.4 | 18.0 → 18.0 | 26.6 → 27.1 | 58.7 → 56.7 | 0 → 0 |
| 80 / 128 / 8 / clean | 1,800 → 1,800 | 12.5 → 21.0 | 18.1 → 18.1 | 21.8 → 22.4 | 22.5 → 28.9 | 0 → 0 |

The paired-loss case drops data fragments 0 and 2 in the same FEC lane every tenth frame, starting at frame 5. The impairment sender handles those frames. The paced sender handles all other frames. Both builds recovered all 180 affected frames. Their median age at delivery fell **26%**, from 25.5 to 18.9 ms, measured from scheduled capture on the same monotonic clock.

Across all profiles, the updated build delivered 9,000 of 9,000 frames, up from 8,909. On the 30 Mbps path, reported dependency drops fell from 50 to zero. Reassembly reports drops with a subsequently delivered frame, so the delivered count is the primary measure. Only one post-startup gap exceeded 100 ms in the baseline. This sample cannot establish a tenfold reduction in stalls.

The clean control paid 8.5 ms more for the first frame and its median longest gap grew by 6.4 ms. P99 also rose by 0.5 ms on the 40 Mbps, 16-packet profile. Scheduling affects these measurements.

Run the following command on each build, replacing the arguments with the corresponding row. For the baseline, copy the updated `motion_link.rs` example into the baseline source tree first. The last two arguments select RTT in milliseconds and deterministic loss (1 for paired loss, 0 otherwise).

```sh
cargo run --release -p quickmote-transport --example motion_link -- 80 128 360 8 1
```

### Hardware click latency control

Five alternating pairs of 30-click runs used H.264 VideoToolbox encode and decode on the same Mac at 1920 × 1200 and 60 Hz. Both builds detected 150 of 150 clicks. The medians of the per-run P50/P95/P99 latencies were **16.34 / 19.80 / 20.51 ms** before and **16.55 / 19.75 / 21.61 ms** after. This clean loopback test showed no clear improvement in click latency. It excludes physical input, monitor scan-out and the Ubuntu encoder.

```sh
cargo run --release -p quickmote-m2 -- click-latency-bench --width 1920 --height 1200 --fps 60 --encoder videotoolbox --decoder videotoolbox --pace-realtime --clicks 30 --json
```

### Reading the viewer counters

Both viewers split cumulative gaps over 100 ms into **delivery stalls / source gaps**. A source gap requires consecutive frame numbers and a host capture completion interval over 100 ms that matches the client gap within 25 ms. Each interval uses its own clock. A quiet desktop and a stalled capture process can both cause source gaps. Unexplained delays and missing frames stay in the delivery stall count. The raw `stutter_count_100ms` remains available to older viewers. The new `source_pause_count_100ms` is a subset of that total.

On macOS, **all display gaps** counts long intervals between local render commits independently, including source gaps and viewer delays. Do not add these to the delivery counters. Display FPS covers the latest two seconds of commits and interval percentiles cover up to 1,000 intervals. A gap is counted only once another frame arrives.

### MVP startup check

The headless `verify-mvp` benchmark now decodes into the capture format, as the existing loopback benchmark does. Even frame dimensions use NV12 and odd dimensions retain BGRA. In two instrumented Proofly runs at 640 × 360 the first compressed frame arrived in 22–24 ms, but asking VideoToolbox for BGRA pushed the first decoded frame to 617 and 908 ms. Three NV12 runs reached that point in 65–73 ms. This explains the lack of margin in the previous one-second check. The failing run did not record individual phase times.

The timer still starts before QUIC connect. The first decoded frame must have a valid buffer size, and a session that ends without decoding fails. The threshold stays below 1,000 ms. This measurement excludes the viewer and is separate from network startup.

## Live Ubuntu-to-Mac comparison

Both endpoints used release builds of `b8d829e` or the updated transport. The host ran on Ubuntu 26.04.1 with GNOME Mutter Wayland capture, an RTX 4070 Laptop GPU and NVENC HEVC. The Mac used a headless client with VideoToolbox decode. The paired connection used mutual TLS and a pinned host certificate. Tailscale reported a direct path at the beginning and end of each run. Input and clipboard were disabled during motion tests.

Five pairs alternated which build ran first. Each session requested 1920 × 1200 at 60 Hz with automatic quality. The Ubuntu test window scrolled a grid at 420 pixels/s, changed scenes every two seconds and updated at most 60 times/s. Each session ran for 16 seconds after the first decoded frame. The Mac measured intervals between decode completions on one clock. FPS excludes the first frame. Percentiles use nearest rank within a run. Rates and times below are medians across the five runs, and counts are totals across 80 seconds per build.

| Motion without injected loss | Baseline | Updated |
| --- | ---: | ---: |
| Connect to first decoded frame | 469.4 ms | 469.1 ms |
| Decoded FPS | 59.56 | 59.38 |
| P95 frame interval | 34.08 ms | 31.39 ms |
| P99 frame interval | 40.67 ms | 37.45 ms |
| P99 range across runs | 40.11–44.85 ms | 33.79–56.14 ms |
| Worst interval in any run | 148.65 ms | 174.06 ms |
| Intervals over 100 ms | 2 | 5 |
| Matching source pauses | 0 | 0 |
| Decoded frames | 4,771 | 4,733 |
| Missing frame sequences through last decoded frame | 0 | 15 |
| QUIC smoothed RTT, median of run medians | 59.0 ms | 23.2 ms |

Four of five pairs had shorter P99 intervals after the change. The remaining pair accounted for all 15 missing sequences and three of the five long intervals. Sequence gaps exclude duplicates, late parity packets and any unobserved tail. The capture rate varied, so the difference in decoded frame totals is not a loss count. The RTT and automatic bitrate varied between sessions. These measurements show no clear overall stability gain or tenfold speedup.

### Native viewer render commits

Five additional alternating pairs used the Swift viewer with VideoToolbox passthrough. Both versions ran in a non-activating 640 × 400 point window with input disabled, the same 1920 × 1200 HEVC source and 600 frames passed to the viewer per session. A temporary timestamp at `recordRenderCommit` sampled the same events as the diagnostics overlay. The table shows medians of whole-session rates and nearest-rank percentiles. The overlay's live FPS window is shorter. Counts cover 3,000 input frames per build.

| Native viewer | Baseline | Updated |
| --- | ---: | ---: |
| Rendered FPS | 57.46 | 59.85 |
| P95 commit interval | 33.07 ms | 32.31 ms |
| P99 commit interval | 37.99 ms | 37.14 ms |
| Total render commits | 2,973 | 2,986 |
| Frames coalesced by the viewer | 27 | 14 |
| Gaps over 100 ms by pair | 1, 0, 0, 12, 1 | 0, 0, 1, 1, 1 |
| Longest gap across all runs | 1,988 ms | 1,933 ms |

The updated viewer had three long gaps versus 14 before. A single baseline run accounted for 12. Both builds paused for 1.91–1.99 seconds after the first four to six commits in two of five sessions. Removing the first three seconds as a secondary analysis gave similar median rates of 59.34 and 59.49 FPS. The startup stalls remained unresolved in that comparison. The follow-up below isolates the queue failure. The headless and native tests ran separately, so their counts cannot be added or attributed to a particular stage.

### Controlled fragment loss on the same connection

Five more alternating pairs ran for 10 seconds per session with the same scrolling workload. Temporary client instrumentation discarded the first arrival of data fragments 0 and 2, after QUIC delivery and before Quickmote reassembly, on every tenth frame starting at sequence 5 when at least four data fragments existed. This forced selective repair on the real link without changing either machine's network settings. The receiver measured elapsed time from the first discarded fragment on its own monotonic clock.

| Pooled affected frames | Baseline | Updated |
| --- | ---: | ---: |
| Median smoothed RTT when loss was injected | 6.82 ms | 6.53 ms |
| Median time to first repair request for a discarded fragment | 11.86 ms | 5.70 ms |
| Median time to complete an affected frame | 17.79 ms | 11.25 ms |
| P95 time to complete an affected frame | 24.00 ms | 20.94 ms |
| Affected frames decoded before cutoff | 290/296 | 284/291 |

Median repair time fell **37%** among completed frames. Three baseline injections were still beyond the last delivered sequence at cutoff. The completion counts include those injections in the denominator. The number of eligible frames varied with compressed size. Across the full streams, missing sequences through the last decoded frame increased from 22 to 38, and intervals over 100 ms increased from three to four. Faster repairs did not translate into fewer missing frames in these runs.

### Click response over Tailscale

The Mac sent 30 clicks per session to an isolated GTK test window on Ubuntu. A temporary version of the remote click benchmark used the existing paired identity, checked the center color and allowed presses only while the target had focus. Mutter delivered the clicks. The Mac detected the resulting color changes in decoded video, allowing 125 ms between trials after each response. This includes the input trip, Ubuntu rendering and the video return trip. It excludes physical mouse latency and panel scan-out.

| Median across five alternating pairs | Baseline | Updated | MVP target |
| --- | ---: | ---: | ---: |
| Click to decoded change, P50 | 60.33 ms | 75.31 ms | <30 ms |
| P95 | 122.43 ms | 125.37 ms | <50 ms |
| P99 | 165.29 ms | 161.23 ms | <80 ms |
| Total confirmed clicks | 150/150 | 150/150 | 100% |

Both builds missed the latency targets. Per-run medians ranged from 41.5 to 78.2 ms before and 42.9 to 77.8 ms after. The measurements do not show a reliable reduction in interactive latency.

### Scope of the live measurements

The measurements covered desktop capture, encoding, transport, decoding, native viewer commits and input in one streaming direction. Physical scan-out and the exact browser video and tab changes from the screenshot remain **UNVERIFIED**. The baseline and updated test binaries ran temporarily. The installed applications were unchanged.

Running `quickmote-m1-bench verify-ubuntu --json` directly on Ubuntu also passed active desktop capture and reconnect without a picker. This separate 1280 × 720 H.264 check used software x264. The Mac-only Proofly run cannot execute the Ubuntu check locally. The no-monitor, locked and signed-out or rebooted scenarios remain **UNVERIFIED**.

## Follow-up on startup stalls and input latency

This comparison uses the **updated** build from the preceding section as its baseline. Both builds include the same pacing and repair changes. The new build changes the client's startup wait and the idle probe interval for interactive sessions. The sessions used the same direct Tailscale connection, paired identities, 1920 × 1200 HEVC source, NVENC and VideoToolbox. Each pair alternated which build ran first. All runs used temporary release binaries. The installed applications were unchanged.

### Opening frame dependencies

An instrumented baseline session showed a 1.98 s pause. The six-slot queue filled while the native viewer was starting. Frame 8 missed its 4 ms enqueue deadline. The host received the client's backpressure request and supplied a replacement keyframe at sequence 10, which also missed its 20 ms deadline. A second request followed about 60 ms after the first, inside the live host's 100 ms keyframe throttle. The client had to skip 120 dependent frames before the next keyframe at sequence 130. There were no incomplete network frames in this run.

The live queue now has a single 200 ms startup allowance measured from the first packet. An available slot still accepts a frame immediately. The queue stays at six slots and the ordinary 4 ms and 20 ms limits apply after startup. A local QUIC regression test delays the first presentation by 90 ms. It rendered 7 of 14 frames before the fix and all 14 afterwards without a keyframe request. The sustained overload test still drops stale frames.

Five alternating pairs repeated the scrolling and scene-change test in the native Swift viewer with 600 frames passed to the viewer per run. Input and clipboard were off. The keep-alive policy was therefore identical for both builds. Render commits and the viewer's coalesced-frame counter account for all 3,000 forwarded frames per build. Rates and percentiles are medians across sessions.

| Native viewer | Before | After |
| --- | ---: | ---: |
| Rendered FPS | 59.85 | 60.46 |
| P95 commit interval | 32.32 ms | 32.32 ms |
| P99 commit interval | 40.69 ms | 42.34 ms |
| Render commits | 2,979 | 2,982 |
| Client queue drops / dependent frames skipped | 6 / 125 | 0 / 0 |
| Backpressure keyframe requests | 6 | 0 |
| Intervals over 100 ms by pair | 1, 0, 0, 1, 10 | 0, 0, 1, 0, 0 |
| Longest commit interval | 1,922 ms | 118 ms |

One baseline run accounted for ten of the twelve long gaps. The improvement in the number of long gaps cannot all be attributed to the queue fix. Median P99 worsened by 1.65 ms. Excluding the first three seconds, median P99 was 40.37 ms before and 36.87 ms after. For the remaining 118 ms gap the host submitted frames 42 and 43 to the transport 15.9 ms apart. They reached the client queue 115.8 ms apart with all six slots free. The delay occurred between submission and reassembly. The measurements do not separate pacing, network transit and receiver scheduling.

Ten additional alternating pairs exercised startup with 175 forwarded frames per session. The baseline had nine queue drops across eight sessions, 131 dependency skips and one 1,956 ms startup pause. The new build had no queue drops, dependency skips or startup pauses over one second. There were three gaps over 100 ms before and one after. The remaining 104 ms gap occurred after 116 commits. The median of each run's worst interval increased from 42.75 to 50.84 ms in this short series.

Across the two native series, 13 of 15 baseline sessions lost a frame to queue pressure and two paused for more than a second at startup. Neither occurred in the 15 updated sessions. These samples cover the test scene and the measured startup times. Longer decoder stalls can still exceed the bounded allowance. Exact browser playback, physical scan-out and the reverse direction remain **UNVERIFIED** in this comparison.

### Input after idle periods

Changing only the client's QUIC keep-alive interval from 5 s to 50 ms reduced the median click response from 76.14 ms to 36.63 ms in a diagnostic sweep of 25 clicks per interval. Returning to 5 s restored the delay (75.35 ms). A session offering input control to a Tailscale peer now uses the shorter interval when the default is configured. This decision happens before the host grants permissions. Incoming traffic resets the timer. An idle session can send up to about 20 probes/s, with additional bandwidth and power use. View-only offers, loopback, disabled probes, non-default intervals and disconnect timeouts retain their previous behavior.

Each build completed five sessions of 30 clicks using the same focus-guarded GTK target and 125 ms pause after each decoded response. Each row gives the median of the five per-run percentiles or a count over all trials. With 30 clicks, nearest-rank P99 is the slowest click in each session.

| Click to decoded change | Before | After | MVP target |
| --- | ---: | ---: | ---: |
| P50 | 76.14 ms | 34.08 ms | <30 ms |
| P95 | 122.64 ms | 38.64 ms | <50 ms |
| P99 | 124.98 ms | 71.40 ms | <80 ms |
| Responses over 100 ms | 17 | 0 | — |
| Confirmed clicks | 150/150 | 150/150 | 100% |

All five pairs improved. The median fell 55% and still missed the 30 ms target. The Mac measured the time from sending input to receiving the changed encoded frame. Subtracting the Ubuntu interval from input injection to handing the frame to transport gives an estimate of round-trip transport and scheduling time without depending on synchronized clocks. Its median dropped from 43.47 to 6.84 ms. The median from injection to GTK handling stayed near 1.25 ms. From GTK handling to the encoded packet it fell from 27.80 to 23.25 ms. These measurements do not identify a particular network hop or power-saving mechanism. They exclude physical mouse and display latency.

## MVP Requirement Checklist

| Requirement Area | Status | Notes |
| --- | --- | --- |
| No Quickmote account, central server, or telemetry | **VERIFIED** | Peer-to-peer Quinn QUIC; local-only `0600` config/trust storage; zero network telemetry |
| Persistent cryptographic identity & mutual-TLS pinning | **VERIFIED** | `FileTrustStore` + `EphemeralIdentity::from_der` + `ClientAuthPolicy` wired into `host --config-dir`/`--require-trust`, `connect`, and tested live over QUIC |
| Headless `pair` single-use 5-min code & QR payload | **VERIFIED** | OS CSPRNG single-use codes in `0600` `pending-pairings.json` across CLI runs; unredacted Tailscale QR URIs; replay & expiry rejected |
| Per-device permissions & instant revocation | **VERIFIED** | `VIEW`, `CONTROL`, `CLIPBOARD` enforced during QUIC handshake; revoked/unpaired peers receive `AccessDenied` |
| Portable client non-persistence (`--portable`) | **VERIFIED** | `StorageMode::PortableEphemeral` writes zero files; opt-in `--remember-pairing` supported |
| Client auto-reconnection (2-min window, instant Cancel) | **VERIFIED** | `ReconnectController` wired into `connect` (initial + mid-session drops) with `SessionCancel` on Ctrl+C/disconnect |
| Host pre-session display layout & lock restoration | **VERIFIED (Core & Loopback)** | `HostLifecycleManager` restores on `SessionCancel` or 120s disconnect timeout (re-locking even on layout restore error) without closing apps or signing out; OS-level hardware display/lock calls remain `UNVERIFIED` |
| Bidirectional UTF-8 text clipboard sync (loop-free) | **VERIFIED** | Live QUIC `ClipboardChannel` (priority `10`) wired into `host` & `connect` and verified with Polish diacritics & SHA-256/origin loop guard |
| Tailscale peer discovery & searchable device catalog | **VERIFIED** | `parse_tailscale_status_json` + `DeviceCatalog` (favorites, paired, manual, search) |
| Full MVP CLI (`devices`, `pair`, `connect`, `status`, `disconnect`, `diagnostics`, `wake`) | **VERIFIED** | Read-only `status`; `disconnect` prunes stale PIDs, signals live client (`SIGINT`), and requires explicit target when >1 sessions active; `wake` honestly reports post-MVP 0.3 |
| Native macOS SwiftUI & Linux GTK4 viewers (EN/PL) | **VERIFIED (Local)** | Verified via Swift/Python unit tests & `--self-test` in M2–M5 |
| Live cross-host Ubuntu ↔ Mac Tailscale sessions | **PARTIAL** | Ubuntu NVENC to Mac VideoToolbox measured at 1920 × 1200. Reverse streaming, clipboard, reconnect and restoration remain unverified across hosts. |
| Live RustDesk head-to-head comparison & camera latency | **UNVERIFIED** | Requires both hosts, RustDesk, and high-speed camera |
| Locked-screen unlock, headless & post-reboot OS transitions | **UNVERIFIED** | Requires non-destructive dedicated test hosts; FileVault pre-boot unlock is a confirmed macOS limitation |
| Packaged desktop tray/main-window shell & idle daemon metrics | **UNVERIFIED** | Requires full desktop app shell & installer packaging |

## Honest `UNVERIFIED` Items

The following items cannot be claimed from local single-host loopback runs and remain explicitly marked **`UNVERIFIED`**:

1. **Remaining cross-host coverage** includes macOS-to-Ubuntu streaming, clipboard synchronization, reconnection, host restoration and the 5120 × 1440 live workload.
2. **Live Quickmote vs RustDesk head-to-head comparison:** Comparing click-to-display latency and text sharpness against RustDesk under identical tailnet conditions requires both hosts and RustDesk configured on the same path.
3. **Physical high-speed camera latency:** Software loopback measures click-to-decoded-frame latency and excludes physical mouse hardware and display panel scan-out latency.
4. **Locked screen, headless no-monitor, and post-reboot/FileVault OS transitions:** Not triggered destructively on the active workstation; FileVault pre-boot unlock remains a confirmed macOS architectural limitation.
5. **Background idle daemon RAM/CPU, main-window RAM/open-time, steady-state 1440p60 single-core CPU%, and `.dmg`/`.deb` installer size:** Current binary size (`7.29 MB`) and active 1440p loopback RSS (`73.00 MB`) are measured on `quickmote-m2`; full GUI shell and idle daemon metrics remain `UNVERIFIED`.

## CLI Runbook

```sh
# Manage paired devices, favorites, permissions, search, and revocation
cargo run --release -p quickmote-m2 -- devices --json
cargo run --release -p quickmote-m2 -- devices --add ubuntu-desktop --addr 127.0.0.1:4433 --fingerprint <sha256> --permissions view,control,clipboard --favorite --json
cargo run --release -p quickmote-m2 -- devices --set-permissions <device-id> view --json
cargo run --release -p quickmote-m2 -- devices --revoke <device-id> --json

# Headless host single-use 5-minute pairing code & redemption
cargo run --release -p quickmote-m2 -- pair --name ubuntu-host --addr 127.0.0.1:4433 --text
cargo run --release -p quickmote-m2 -- pair --accept-code <XXXX-XXXX> --peer-name mac-client --peer-fingerprint <sha256> --json

# Connect by paired name (pinned fingerprint + 2-min auto-reconnect), inspect status/diagnostics, disconnect, or wake
cargo run --release -p quickmote-m2 -- connect ubuntu-desktop --reconnect-window-secs 120 --json
cargo run --release -p quickmote-m2 -- status --portable --json
cargo run --release -p quickmote-m2 -- disconnect [target] --json
cargo run --release -p quickmote-m2 -- diagnostics --json
cargo run --release -p quickmote-m2 -- wake ubuntu-desktop --json

# Run live Milestone M6 end-to-end verification
cargo run --release -p quickmote-m2 -- verify-mvp --width 2560 --height 1440 --fps 60 --clicks 8 --pace-realtime --json
```
