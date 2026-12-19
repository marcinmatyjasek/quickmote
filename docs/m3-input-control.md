# Milestone M3 — Control Ubuntu from the Mac over QUIC

This document records the Milestone M3 architecture, TDD test seams, bidirectional QUIC input transport (`PointerPosition` datagrams + priority-30 reliable `InputEvents` stream), macOS-to-Linux keymap and Polish diacritics handling, customizable local viewer shortcuts, native macOS SwiftUI input capture (`apps/macos-viewer`), local `<mac-host>` loopback click-to-display latency validation, the `<ubuntu-host>` to `<mac-host>` Tailscale runbook, and remaining `UNVERIFIED` live gaps.

All host-identifying details, personal paths, device IDs, and tailnet addresses are intentionally omitted.

---

## Scope & Status Summary

| Area | Status | Summary |
| --- | --- | --- |
| **Input wire protocol (`quickmote-protocol`)** | **Implemented & Verified Locally** | `PointerPositionDatagram` (`21` bytes, channel `1`), `PointerOrderFilter` monotonic drop filter, `DatagramChannel` demuxer, and `InputEvent` / `InputEventPayload` (`MouseButton`, `MouseScroll`, `KeyEvent`, `UnicodeText`, `ReleaseAll`) with bounded framing (`MAX_INPUT_EVENT_BYTES = 4096`, `MAX_UNICODE_TEXT_BYTES = 256`) (62 tests; 28 new M3 tests). |
| **Input translation, injector & latency (`quickmote-input`)** | **Implemented & Verified Locally** | macOS virtual keycode -> Linux evdev keymap, 18 Polish diacritics via XKB Unicode keysyms (`0x0100_0000 \| codepoint`), `AutoTranslate` / `Physical` / `Custom` shortcut modes, terminal `Ctrl` preservation, `LocalShortcutConfig`, `WaylandRemoteDesktopInjector` (GNOME Mutter / XDG Portal RemoteDesktop bridge seam), `FakeInputInjector`, `RegionColorDetector`, and `ClickLatencyCollector` (43 tests). |
| **Bidirectional QUIC input transport (`quickmote-transport`)** | **Implemented & Verified Locally** | `FeatureFlags::INPUT_CONTROL` capability gating, `ClientInputSender` / `HostInputReceiver`, unreliable channel-1 pointer datagrams with out-of-order filtering, and dedicated unidirectional reliable `InputEvents` stream at Quinn priority `30` (> `SessionControl` `20`), verified concurrently with live QUIC video (31 tests; 11 new M3 tests). |
| **Native macOS SwiftUI viewer (`apps/macos-viewer`)** | **Implemented & Verified Locally** | Mouse move/button/drag, trackpad/wheel scroll, keyboard & Polish UTF-8 capture, aspect-fit `VideoCoordinateMapper`, `QM3P`/`QM3I` binary stdout pipe framing (`InputPipeProtocol`), customizable `LocalShortcutProfile` (`Ctrl+Option+D/Esc/F/L/Q`), focus-loss `release_all` guard, and EN/PL input status HUD (51 XCTests + `--self-test` verified). |
| **CLI integration & click-latency harness (`quickmote-m2` + `scripts/click-latency-target.py`)** | **Implemented & Verified Locally** | `host --input <auto\|wayland\|fake\|none>`, `client --input/--no-input --input-mode <auto-translate\|physical>`, `click-latency-bench` (local QUIC loopback & live `--connect` remote modes with real-clock P50/P95/P99 and longest-freeze telemetry), and `scripts/click-latency-target.py` GTK3/Tkinter click-to-color-flip target (34 Rust tests). |
| **Local `<mac-host>` QUIC loopback click-to-display** | **Verified Locally** | End-to-end pointer, scroll, Polish UTF-8, `Cmd`->`Ctrl`, terminal `Ctrl` preservation, and real-clock click-to-display loopback validated across `fake`, `software-x264`, and `videotoolbox` FFmpeg pipes (`10/10` clicks detected, `0` timeouts). |
| **Live `<ubuntu-host>` -> `<mac-host>` interactive control & click-to-display latency over Tailscale** | **`UNVERIFIED`** | Live cross-host macOS-to-Ubuntu Wayland RemoteDesktop control and live Tailscale click-to-display latency (`scripts/click-latency-target.py` + `click-latency-bench --connect`) have not yet been executed across both machines and remain `UNVERIFIED` until run using the runbook below. |

---

## Architecture & TDD Seams

Milestone M3 extends `quickmote-protocol`, `quickmote-transport`, `quickmote-m2`, and `apps/macos-viewer`, and introduces `crates/quickmote-input` plus `scripts/click-latency-target.py`:

### 1. `crates/quickmote-protocol` (62 tests; 28 new M3 tests)

- **Pointer datagram wire format (`input.rs`):** `PointerPositionDatagram` encodes a fixed `21`-byte big-endian payload prefixed with channel `1` (`POINTER_DATAGRAM_CHANNEL`) carrying monotonic `sequence`, normalized `x_norm`/`y_norm` (`0..=65535`), and `client_ts_us`.
- **Out-of-order protection (`PointerOrderFilter`):** Drops duplicate or stale pointer datagrams so late network packets never pull the remote cursor backwards.
- **Reliable input events (`InputEvent` / `InputEventPayload`):** Length-prefixed binary framing (`MAX_INPUT_EVENT_BYTES = 4096`) for `MouseButton`, `MouseScroll` (`1/120` wheel notches), `KeyEvent` (`evdev` keycode + `KeyState` + `ModifierFlags`), `UnicodeText` (UTF-8 up to `MAX_UNICODE_TEXT_BYTES = 256` bytes), and `ReleaseAll` (clears stuck modifiers/keys on focus loss or disconnect).
- **Datagram channel demuxer (`DatagramChannel`):** `classify_datagram_channel` routes channel `1` (`PointerPosition`) and channel `2` (`VideoMedia`) cleanly on the shared QUIC datagram socket.

### 2. `crates/quickmote-input` (43 tests)

- **macOS -> Linux keymap & Polish diacritics (`keymap.rs`):** Translates macOS virtual keycodes to Linux `evdev` keycodes (`mac_keycode_to_evdev`), recognizes all 18 Polish diacritics (`ą ć ę ł ń ó ś ź ż` and uppercase `Ą Ć Ę Ł Ń Ó Ś Ź Ż`) from composed macOS characters or Right-Option (`AltGr`) chords (`polish_char_from_option`) without hijacking Left-Option (`Alt`) terminal chords, and maps them to XKB Unicode keysyms (`char_to_xkb_keysym`, `0x0100_0000 | codepoint`) delivered via `UnicodeText` so typing works identically regardless of the remote Ubuntu keyboard layout.
- **Shortcut translation modes (`KeyMappingMode`):**
  - `AutoTranslate` (default): Defers Command (`Super`) press until chord resolution (preventing bare `Super` taps from triggering GNOME Activities Overview during `Cmd+C`/`Cmd+V`), remaps common macOS `Cmd` editing/browser shortcuts (`Cmd+C/V/X/Z/Shift+Z/A/S/F/T/W/L/R/N/P`) to Linux `Ctrl` equivalents while keeping `Ctrl+C`, `Ctrl+D`, `Ctrl+Z`, `Ctrl+R`, and `Ctrl+L` untouched for Linux terminals.
  - `Physical`: Forwards physical macOS keycodes 1:1 to Linux `evdev` codes (`Cmd` -> `Super`/`Meta`) with no shortcut rewriting.
  - `Custom(Vec<CustomShortcutRule>)`: Engine-level user-defined shortcut overrides implemented and unit-tested in `quickmote-input` (CLI/UI rule editor deferred to follow-up MVP UI work).
- **Customizable local shortcuts (`LocalShortcutConfig` & `LocalShortcutProfile`):** Rust `LocalShortcutConfig` (`quickmote-input`) provides customizable non-colliding `Ctrl+Alt+<key>` bindings (`R` reconnect last, `M` switch monitor, `F` fullscreen, `Esc` release keyboard capture, `D` diagnostics HUD, `Q` end session) with conflict detection; `apps/macos-viewer`'s `LocalShortcutProfile` enforces `Ctrl+Option+<key>` (`D` HUD, `Esc` release capture, `F` fullscreen, `L` EN/PL language toggle, `Q` end session, plus plain `D` when capture is released).
- **Wayland RemoteDesktop injector seam (`injector.rs`, `wayland_input.rs`):** `InputInjector` trait backed by deterministic `FakeInputInjector` / `NoopInputInjector` and live `WaylandRemoteDesktopInjector` (preferring direct GNOME `org.gnome.Mutter.RemoteDesktop` paired with `org.gnome.Mutter.ScreenCast` for `NotifyPointerMotionAbsolute`, falling back to `org.freedesktop.portal.RemoteDesktop` + `ScreenCast` absolute stream or origin-homed relative positioning, with Wayland-direction scroll conversion and `ReleaseAll` safety cleanup on teardown).
- **Click-to-display latency measurement (`latency.rs`):** `RegionColorDetector` samples a centered BGRA `PixelRegion` and detects Euclidean RGB color flips (`>= threshold`), while `ClickLatencyCollector` computes single-clock `min`/`mean`/`p50`/`p95`/`p99`/`max`, `longest_freeze_ms`, and MVP target checks (`p50 <= 30 ms`, `p95 <= 50 ms`, `p99 <= 80 ms`).

### 3. `crates/quickmote-transport` (31 tests; 11 new M3 tests)

- **QUIC traffic priorities:**
  - `TrafficClass::PointerPosition` -> unreliable QUIC datagram channel `1` (highest priority rank, zero head-of-line blocking, stale packets dropped by `PointerOrderFilter`).
  - `TrafficClass::InputEvents` -> dedicated client-to-host unidirectional reliable QUIC stream set to Quinn stream priority `30`, strictly higher than `TrafficClass::SessionControl` (`20`) and independent of `VideoMedia` datagrams (channel `2`).
- **Capability-gated channels:** `ClientInputSender` (`client.take_input_sender()`) and `HostInputReceiver` (`host.take_input_receiver()`) are enabled only when both peers negotiate `FeatureFlags::INPUT_CONTROL`; tests verify clean refusal when unnegotiated, priority-30 ordered delivery of clicks/scroll/keys/Polish UTF-8/`ReleaseAll`, out-of-order pointer drop counts, and concurrent video + input traffic over one QUIC connection.

### 4. `apps/macos-viewer` (51 XCTests) & `crates/quickmote-m2` (34 tests) + `scripts/click-latency-target.py`

- **Native macOS SwiftUI input capture (`apps/macos-viewer`):** Captures pointer moves, drags, buttons, scroll wheels/trackpad gestures, keyboard events, and composed Polish UTF-8 characters; maps window coordinates through `VideoCoordinateMapper` (letterbox/pillarbox aspect-fit clamping); frames binary `QM3P` (20-byte pointer) and `QM3I` (JSON discrete event) messages over stdout (`InputPipeProtocol`); intercepts customizable local viewer shortcuts (`LocalShortcutProfile`: `Ctrl+Option+D/Esc/F/L/Q`, plus plain `D` when capture is released); sends `release_all` on window blur; and renders localized EN/PL input-capture status in the diagnostics HUD.
- **Rust client/host bridge & benchmark (`crates/quickmote-m2`):** Reads `QM3P`/`QM3I` from `QuickmoteViewer`, translates macOS key events via `InputTranslator`, forwards over `ClientInputSender`, dispatches on the host via `HostInputReceiver` -> `InputInjector`, and provides `click-latency-bench` (both self-contained loopback and live `--connect` remote measurement against `scripts/click-latency-target.py`).

---

## Local End-to-End QUIC Loopback Click-to-Display Validation (`<mac-host>`)

> **Scope boundary:** The measurements below were collected locally on `<mac-host>` (`macos-aarch64`) using `quickmote-m2 click-latency-bench` (`1280x720@60fps`, `10` clicks, `--pace-realtime`) over real Quinn QUIC loopback with pinned SHA-256 TLS. They verify full M3 input delivery and single-clock visual flip detection locally and are **NOT** live `<ubuntu-host>` -> `<mac-host>` Tailscale measurements.

### Measured Local Loopback Runs (`1280x720`, `60 FPS`, `10` clicks, `--pace-realtime`)

| Encoder -> Decoder | Clicks (Det / TO) | Min (ms) | Mean (ms) | P50 (ms) | P95 (ms) | P99 (ms) | Max (ms) | Longest Freeze (ms) | Functional Checks |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `fake` -> `fake` (transport-only baseline) | `10 / 0` | `12.963` | `15.974` | `14.329` | `20.317` | `20.317` | `20.317` | `20.459` | All `true` (`pointer=5`, scroll, Polish UTF-8, `Cmd`->`Ctrl`, terminal `Ctrl`) |
| `software-x264` -> `software-h264` (FFmpeg pipes) | `10 / 0` | `91.137` | `99.200` | `100.182` | `101.450` | `101.450` | `101.450` | `22.144` | All `true` (`pointer=5`, scroll, Polish UTF-8, `Cmd`->`Ctrl`, terminal `Ctrl`) |
| `videotoolbox` -> `videotoolbox` (FFmpeg pipes) | `10 / 0` | `178.949` | `182.989` | `182.416` | `186.899` | `186.899` | `186.899` | `21.241` | All `true` (`pointer=5`, scroll, Polish UTF-8, `Cmd`->`Ctrl`, terminal `Ctrl`) |

### Latency Analysis & M4 Optimization Path

- **Software measurement scope caveat:** Software click-to-display benchmarks measure from client event submission to decoded frame color flip on one client clock; they intentionally omit physical mouse/keyboard switch debounce and physical monitor scan-out latency, which require independent physical measurement (e.g. high-speed camera) in M4.
- **Transport & pacing overhead is well below target:** The `fake -> fake` QUIC loopback baseline achieves **`14.329 ms` P50 / `20.317 ms` P95/P99** (dominated by one `16.67 ms` 60 FPS frame interval), meeting all MVP latency targets (`p50 <= 30 ms`, `p95 <= 50 ms`, `p99 <= 80 ms`) with `0` timeouts and `longest_freeze 20.459 ms`.
- **Why FFmpeg subprocess pipes miss `< 30 ms`:** Both `software-x264 -> software-h264` (`100.182 ms` P50) and `videotoolbox -> videotoolbox` (`182.416 ms` P50) route frames through external `ffmpeg` stdin/stdout subprocesses that buffer multiple frames in both the encoder and decoder (~5–10 frames total at 60 FPS).
- **How M4 closes the gap:** Live `QuickmoteViewer` already decodes compressed H.264 (`QM2H`) in-process via Apple `VTDecompressionSession` at `~0.8 ms` P50 (`--self-test`). In Milestone M4, replacing the FFmpeg encoder/decoder CLI subprocess pipes in both the live host encoder and the benchmark decoder path with direct in-process hardware APIs (NVENC/VA-API on Linux, `VTDecompressionSession` on macOS) removes subprocess frame queueing to bring end-to-end click-to-display latency into the `< 30 ms` target window.

---

## Live `<ubuntu-host>` -> `<mac-host>` Tailscale Runbook (`UNVERIFIED`)

### A. Interactive Control Session (`<mac-host>` controlling `<ubuntu-host>`)

1. **Build the native macOS SwiftUI viewer on `<mac-host>`:**
   ```sh
   (cd apps/macos-viewer && swift build -c release)
   ```
2. **Start the QUIC video + RemoteDesktop input host on `<ubuntu-host>`:**
   ```sh
   cargo run --release -p quickmote-m2 -- host \
     --bind <ubuntu-tailscale-ip>:4433 \
     --source wayland --wayland-backend auto --unattended \
     --input auto --input-backend auto \
     --encoder auto --width 1920 --height 1080 --fps 60 --bitrate-kbps 12000
   ```
   Copy the `TLS SHA-256 fingerprint` printed on `stderr`.
3. **Connect from `<mac-host>` with M3 input enabled:**
   ```sh
   cargo run --release -p quickmote-m2 -- client \
     --connect <ubuntu-tailscale-ip>:4433 \
     --fingerprint <sha256-hex> \
     --decoder auto --render macos-window \
     --input-mode auto-translate --lang pl
   ```
   Verify pointer movement, left/right click, trackpad scroll, Polish typing (`ą ć ę ł ń ó ś ź ż`), `Cmd+C`/`Cmd+V` -> `Ctrl+C`/`Ctrl+V`, terminal `Ctrl+C`/`Ctrl+D`/`Ctrl+L`, and local shortcuts (`Ctrl+Option+D` HUD, `Ctrl+Option+Esc` release keyboard capture, `Ctrl+Option+F` fullscreen, `Ctrl+Option+L` EN/PL, `Ctrl+Option+Q` end session).

   Click the top row of the remote desktop in a window and in full screen. The macOS title bar holds the connection status, keyboard capture button and diagnostics button. The ellipsis menu contains language, full screen, trackpad permissions when needed, and End Session. In full screen, reveal the native title bar to use these controls. Quickmote.app starts sessions with diagnostics hidden. When enabled, the diagnostics overlay passes clicks through to the remote desktop.

### B. Live Click-to-Display Latency Benchmark over Tailscale (`UNVERIFIED`)

1. **On `<ubuntu-host>`, open the fullscreen click-to-color-flip target window:**
   ```sh
   python3 scripts/click-latency-target.py
   ```
2. **Keep `quickmote-m2 host` running on `<ubuntu-host>` (with `--input auto` and `--source wayland`).**
3. **On `<mac-host>`, run `click-latency-bench` against the live Ubuntu host:**
   ```sh
   cargo run --release -p quickmote-m2 -- click-latency-bench \
     --connect <ubuntu-tailscale-ip>:4433 \
     --fingerprint <sha256-hex> \
     --clicks 20 --json
   ```

---

## Verification Gaps & Next Concrete Step

- **Remaining `UNVERIFIED` items:**
  1. Live `<mac-host>` -> `<ubuntu-host>` Wayland RemoteDesktop interactive session over Tailscale (mouse, scroll, Polish diacritics, `AutoTranslate` shortcuts, and terminal `Ctrl` keys on real GNOME Mutter / XDG Portal).
  2. Live `<ubuntu-host>` -> `<mac-host>` Tailscale click-to-display latency measurement via `scripts/click-latency-target.py` and `quickmote-m2 click-latency-bench --connect`.
- **Next concrete step (M4 readiness):** Execute the live Tailscale runbook above to record the baseline cross-host M3 click-to-display numbers, then proceed to Milestone M4 to eliminate remaining FFmpeg subprocess buffering via direct in-process hardware encode/decode and run head-to-head latency comparisons against RustDesk.
