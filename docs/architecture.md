# Architecture and engineering notes

Quickmote is a cross-platform remote desktop stack split across a Rust core engine and native desktop frontends for macOS and Linux.

![Inside a Quickmote session](media/session.svg)

## Workspace layout

| Component | Language | Responsibility |
| --- | --- | --- |
| `crates/quickmote-protocol` | Rust | Wire framing, datagram fragmentation, reassembly, NACK scheduling, input, and clipboard codecs |
| `crates/quickmote-transport` | Rust | Quinn QUIC sessions, mutual TLS fingerprint verification, adaptive burst pacing, and Tailscale path checks |
| `crates/quickmote-media` | Rust | Hardware/software H.264 and HEVC encode/decode, in-process VideoToolbox, ABR controller, and quality profiles |
| `crates/quickmote-capture` | Rust | macOS ScreenCaptureKit bridge, Linux PipeWire/XDG Portal capture, and synthetic test sources |
| `crates/quickmote-input` | Rust | CoreGraphics `CGEvent` injection, Wayland/uinput input backends, keymap translation, and latency measurement |
| `crates/quickmote-core` | Rust | Device identity, two-screen one-time pairing, trust store, permissions, reconnect state, and clipboard sync |
| `crates/quickmote-probe` | Rust | Read-only host capability inspector distinguishing confirmed, unavailable, missing-permission, and unknown states |
| `crates/quickmote-cli` | Rust | CLI entry point, host/viewer session orchestration, and benchmark runners |
| `apps/macos-viewer` | Swift / SwiftUI | Native macOS desktop app, menu bar agent, in-process viewer window, and ScreenCaptureKit helper |
| `apps/linux-viewer` | Python / GTK 4 | Native Linux desktop app, in-process GStreamer NV12 viewer, and `evdev`/GTK 4 trackpad gesture capture |

## Data plane over QUIC

Quickmote separates latency-sensitive traffic from state-sensitive traffic on a single QUIC connection over [Tailscale](https://tailscale.com/docs/how-to/quickstart):

- **Video frames** travel as fragmented QUIC datagrams so a dropped packet never stalls later frames behind head-of-line blocking.
- **Pointer movements** also use datagrams with latest-wins semantics so cursor motion stays current under load.
- **Keys, clicks, control messages, and clipboard text** use reliable QUIC streams so discrete events arrive in order without silent loss.
- **Lazy host startup** binds the UDP listener immediately and negotiates display resolution, codec, and bitrate after mutual authentication, avoiding idle capture overhead.

## Technical problems and how Quickmote solved them

### 1. Stopping NACK storms and dropped rescue keyframes on reordered networks

**Problem.** Fragmented video datagrams over Wi-Fi or Tailscale frequently arrive slightly out of order. Treating any sequence gap as packet loss triggered spurious NACK retries, and dropping out-of-order P-frames while awaiting a recovery keyframe could advance the discard watermark past an earlier rescue IDR frame.

**Solution.** `crates/quickmote-protocol/src/reassembly.rs` tracks per-fragment missing timestamps (`frag_missing_since_us`) before emitting a NACK, spaces retries by `1.25 × RTT` with a `1 × RTT` deadline margin so doomed retries aren't sent, and records dropped P-frames in a bounded `awaiting_keyframe_dropped_seqs` set instead of advancing `discarded_up_to`. Regression tests verify zero spurious NACKs on reordered 60 KB zero-loss frames and clean acceptance of out-of-order rescue IDRs.

### 2. Smoothing QUIC burst loss without adding constant latency

**Problem.** Sending all fragments of a large keyframe or high-motion frame back-to-back can overflow downstream router or Wi-Fi queues even when the local socket buffer looks healthy, causing repeating frame loss.

**Solution.** `crates/quickmote-transport/src/pacing.rs` monitors downstream QUIC loss and client NACK feedback, spreads large keyframes across extra bursts so shallow queues aren't overwhelmed, and bounds NACK retransmissions when the QUIC send buffer is tight. Once the link recovers, it relaxes back to native pacing.

### 3. Eliminating raw-pixel pipe bottlenecks

**Problem.** Passing decoded raw frames between subprocesses added serialization overhead and pushed 720p macOS loopback click P50 latency to 182.4 ms with FFmpeg VideoToolbox pipes.

**Solution.** Quickmote moved VideoToolbox encoding and decoding in-process and added compressed passthrough streams:

- On macOS, ScreenCaptureKit feeds VideoToolbox directly (`QMEH` compressed output, HEVC-first with H.264 fallback) using `AverageBitRate` with `DataRateLimits`, monotonic frame-index PTS, and filler NAL stripping (`HEVC` type 38 / `H.264` type 12) so idle screens don't inflate frames. In `Auto` resolution mode, the host caps capture bounds to the viewer's advertised display size. This drops 720p loopback click P50 to **15.0 ms** and pushes 5120 × 1440 ultrawide loopback from **33.8 FPS** (software H.264) to **88.8 FPS** (hardware HEVC).
- On Linux, the GTK 4 viewer receives compressed `QM2H` Annex-B access units and decodes them in-process via GStreamer (`NVDEC`, `VA-API`, `Vulkan`, or `avdec`). After first-frame warmup, `appsink` delivers decoded NV12 frames asynchronously via `new-sample` into single-copy `GLib.Bytes` buffers for `Gdk.MemoryTextureBuilder` with matching CICP color state.
- On live Ubuntu → Mac sessions (1920 × 1200 at 60 Hz over direct Tailscale), shortening idle probes cut median input-to-decoded-color-change P50 from **76.14 ms** to **34.08 ms** across 150 confirmed clicks.

### 4. Inheriting macOS TCC Accessibility grants for `CGEventTap`

**Problem.** macOS Transparency, Consent, and Control (TCC) scopes Accessibility and Input Monitoring permissions to the signed application bundle. Running the viewer window as a separate helper process meant `CGEventTap` could fail to intercept fullscreen shortcuts and gestures even after the user granted permissions to Quickmote.

**Solution.** `apps/macos-viewer/Sources/QuickmoteViewerUI/ViewerSessionWindowController.swift` hosts the viewer window in-process inside `Quickmote.app` while communicating with the Rust session engine over a stdio pipe, so `CGEventTap` runs directly under the main bundle's TCC identity.

### 5. Cross-platform multi-touch gestures and zero-disk guest pairing

**Problem.** Sending multi-finger trackpad gestures from Linux GNOME Wayland to macOS requires raw touch-slot fidelity that standard window events drop, and guest connections must avoid leaving persistent credentials on a borrowed computer.

**Solution.** `apps/linux-viewer/evdev_touchpad.py` captures multi-slot `evdev` touchpad frames (with a GTK 4 anchor fallback) and translates them into macOS staggered-lift touch events. For trust, `crates/quickmote-core/src/pairing.rs` keeps one-time pairing codes inactive until the host operator confirms matching codes on both screens, and portable mode runs pairing and streaming in one process with an in-memory identity that writes zero client credential files to disk.

## Further reading

See [Benchmark results](benchmarks.md) for hardware measurements and [Developer guide](development.md) for local build and verification commands.
