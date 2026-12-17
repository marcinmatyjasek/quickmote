# Milestone M5 — Control the Mac from Ubuntu

This report documents Quickmote Milestone **M5** (`Ubuntu client -> macOS host`), covering live macOS `ScreenCaptureKit` capture, in-process hardware `VideoToolbox` encoding, native CoreGraphics (`CGEvent`) host input injection, Linux-to-macOS keymap/shortcut/Polish-diacritic translation, the native Linux GTK4 viewer (`apps/linux-viewer`), five-state unattended-access audit results, and confirmed macOS platform limitations.

All personal home-directory paths, device identifiers, and private Tailscale addresses are omitted.

---

## Architecture & Implemented Deliverables

1. **macOS Host ScreenCaptureKit Bridge (`apps/macos-viewer` + `crates/quickmote-capture`):**
   - `QuickmoteMacCapture` Swift executable (`QuickmoteMacCaptureCore` library + 21 XCTest cases) captures the active macOS display via Apple `ScreenCaptureKit` (`SCShareableContent` + `SCStream`) with GPU-scaled `NV12` / `BGRA8` output, tight row-stride stripping, `SIGPIPE`-safe streaming, `--self-test`, and read-only `--probe-json`.
   - Streams raw frames over the 41-byte big-endian `QMMC` binary pipe protocol into `MacOsScreenCaptureSource` (`impl FrameSource + Send` in `crates/quickmote-capture/src/macos.rs`), paired with the 5-state audit model (`M5ExperimentMatrix`, `evaluate_macos_m5_matrix` in `crates/quickmote-capture/src/macos_matrix.rs`).
2. **macOS Host Native Input Injector & Linux-to-macOS Translator (`crates/quickmote-input`):**
   - Exact bijective inverse keymap `evdev_to_mac_keycode` (82 mapped keycodes) and stateful `LinuxToMacInputTranslator` (`Physical`, `AutoTranslate`, `Custom`): remaps standard Linux desktop `Ctrl+C/V/X/Z/A/S/F/W/T/L/N/P/R/Q` to macOS `Command+<key>` (`SUPER`), preserves terminal chords (`Ctrl+D/E/U/K/B/G/H/J/O`, `Ctrl+Alt+<key>`), and forwards all 18 Polish diacritics (`ą ć ę ł ń ó ś ź ż Ą Ć Ę Ł Ń Ó Ś Ź Ż`) via `InputEventPayload::UnicodeText`.
   - Zero-dependency Apple CoreGraphics/ApplicationServices FFI injector `MacOsCgEventInjector` (`crates/quickmote-input/src/macos_input.rs`) with `AXIsProcessTrusted()` preflight, cross-platform `MacOsEventPlanner` (drag-state tracking, multi-click counting, smooth pixel scroll, UTF-16 `<= 20`-unit chunking without splitting surrogate pairs, and `release_all` safety cleanup).
3. **Native Linux GTK4 Viewer (`apps/linux-viewer`):**
   - `quickmote_linux_viewer.py` + zero-GTK stdlib core `viewer_core.py` (39 `unittest` cases + offline `--self-test`) implementing `QM2F`/`QM2M`/`QM2E` stdin video/telemetry decoding (`Gdk.MemoryTexture` BGRA8 rendering on `Gtk.Picture`), auto-hiding top toolbar, toggleable English/Polish (`--lang en|pl`) diagnostics HUD, non-conflicting local shortcuts (`Ctrl+Alt+Shift+Q/F/S/K`), and `QM3P`/`QM3I` (`linux_key`, `mouse_button`, `mouse_scroll`, `unicode_text`, `release_all`) stdout input capture.
4. **End-to-End CLI Integration (`crates/quickmote-m2`):**
   - `host --source macos --input macos` (or `--source auto --input auto` on macOS).
   - `client --render linux-window --lang en|pl` backed by `LinuxWindowSink` and `translate_linux_viewer_input`.
   - `verify-macos` subcommand executing live `QuickmoteMacCapture --probe-json`, `ScreenCaptureKit -> VideoToolbox` capture+encode benchmarking, QUIC loopback click-to-display verification, Linux-to-macOS input checks, and the honest 5-state macOS host matrix.

---

## Live macOS Host Measurements (`<mac-host>`)

Measured in `--release` on `<mac-host>` (Apple M4 Pro, `macos-aarch64`, 1 active `5120x1440` display, Screen Recording + Accessibility granted for the active terminal session):

| Profile | Capture P50 / P95 (`ScreenCaptureKit`) | Encode P50 / P95 (`VideoToolbox` HW) | Synthetic QUIC Loopback Click P50 / P95 / P99* | Reconnect Without Picker | MVP Target (`< 30/50/80 ms`) |
| --- | ---: | ---: | ---: | --- | --- |
| `1280x720 @ 60 FPS` (H.264) | `1.900 ms` / `2.223 ms` (`30/30` non-zero) | `4.857 ms` / `14.319 ms` (`62.0 FPS`, `1201 kbps`) | `6.256 ms` / `10.377 ms` / `10.377 ms` (`0` timeouts) | `true` | **PASS** |
| `2560x1440 @ 60 FPS` (H.264) | `1.479 ms` / `1.975 ms` (`30/30` non-zero) | `9.898 ms` / `10.449 ms` (`19.4 FPS` idle, `973 kbps`) | `18.563 ms` / `18.937 ms` / `18.937 ms` (`0` timeouts) | `true` | **PASS** |
| `5120x1440 @ 60 FPS` (HEVC) | `0.598 ms` / `1.057 ms` (`20/20` non-zero) | `9.273 ms` / `10.231 ms` (`63.6 FPS`, `9388 kbps`) | `18.320 ms` / `18.528 ms` / `18.528 ms` (`0` timeouts) | `true` | **PASS** |

*\*Notes:*
- *Idle desktop FPS:* On a static macOS desktop, `SCStream` delivers frames on compositor damage cadence rather than duplicating identical frames (`19.4 FPS` observed on idle `2560x1440`); under motion or native capture it sustains `> 60 FPS` (`62.0 FPS` at 720p60, `63.6 FPS` at native `5120x1440` HEVC).
- *Synthetic loopback vs. live cross-host click latency:* The QUIC loopback click-to-display column exercises `ReactiveClickFrameSource` + `VideoToolbox` + Quinn QUIC + `FakeInputInjector` locally; live cross-host click latency over Tailscale with live `ScreenCaptureKit` + `CGEvent` remains **`UNVERIFIED`** until measured against an online Ubuntu peer.
- *Aspect ratio matching:* `QuickmoteMacCapture` sets `SCStreamConfiguration.scalesToFit = true` so `0..=65535` normalized coordinates align 1:1 with `CGDisplayBounds`; for ultrawide `5120x1440` (32:9) displays, choose a matching aspect ratio (e.g. `5120x1440` or `2560x720`) to avoid horizontal stretching.

---

## Five-State macOS Host Verification Matrix

| Scenario | Status | Confirmed Limitation | Evidence / Observation | Mitigation / Operational Guidance |
| --- | --- | --- | --- | --- |
| `active-desktop-with-monitor` | **PASSED** | No | `displays=1 (5120x1440)`, `30/30` non-zero NV12 frames (`1.48–1.90 ms` capture P50), `screen_recording=true`, `accessibility=true`, hardware `VideoToolbox` encode PASS | Grant Screen Recording and Accessibility TCC permissions to the signed host binary in System Settings → Privacy & Security. |
| `reconnect-without-picker` | **PASSED** | No | Second consecutive `SCStream` session started and produced non-zero frames with zero OS display picker | Keep a stable code signature / app bundle identity so macOS TCC grants persist across reconnects. |
| `headless-no-monitor` | **UNVERIFIED** | Pending live headless test | `1` physical display attached; monitor was not disconnected automatically | Attach an HDMI/DisplayPort dummy plug or configure a macOS virtual display driver (`CGVirtualDisplay`) on headless Macs. |
| `locked-screen` | **UNVERIFIED** | Yes (documented OS boundary) | Active session was unlocked; lock screen was not triggered destructively | macOS WindowServer restricts `ScreenCaptureKit` frames and synthetic `CGEvent` unlock input while locked. Keep the session unlocked during active unattended work or unlock locally / via macOS Screen Sharing. |
| `post-reboot-and-filevault` | **UNVERIFIED** | **Yes (confirmed on `<mac-host>`)** | `filevault=on`, `womp=on`; reboot was not triggered destructively | FileVault blocks pre-boot networking/Tailscale until local disk unlock, and macOS Aqua GUI user agents require interactive sign-in before `ScreenCaptureKit` / Accessibility run. Use local unlock or `fdesetup authrestart` for planned reboots. |

---

## Confirmed macOS Platform Limitations & Remaining `UNVERIFIED` Scope

### Confirmed Platform Limitations
1. **FileVault pre-boot boundary:** FileVault is confirmed **On** on `<mac-host>`. Cold reboots cannot expose Tailscale or user-level capture/input agents prior to local pre-boot disk unlock (Quickmote intentionally does not disable FileVault).
2. **Aqua GUI session & TCC bundle identity:** `ScreenCaptureKit` and `CGEvent` Accessibility trust only operate inside a signed-in Aqua GUI user session. Terminal-session TCC grants do not transfer to a standalone signed `.app` bundle, and modern macOS versions enforce periodic Screen Recording re-consent prompts.
3. **Lock-screen security boundary:** macOS WindowServer blocks synthetic `CGEvent` password entry and pauses/restricts `ScreenCaptureKit` capture on the lock screen.

### Remaining `UNVERIFIED` Items
- **Live cross-host Ubuntu GTK4 client → macOS host session over Tailscale** (including live `ScreenCaptureKit` + `CGEvent` click-to-display latency; requires both hosts online on the tailnet simultaneously).
- **Signed `.app` bundle TCC onboarding** (M5 verified the unsigned CLI binary `QuickmoteMacCapture` under terminal-session TCC grants; standalone signed `.app` bundle TCC onboarding & periodic re-consent remain to be verified during M6 packaging).
- **Live headless macOS capture** with physical display disconnected (`headless-no-monitor`).
- **Live locked-screen transition** (`locked-screen`) and **cold reboot** (`post-reboot-and-filevault`), intentionally avoided as destructive host actions during automated checks.

---

## How to Run (Both Directions)

### Direction 1 — Control Mac from Ubuntu (M5: Ubuntu Client → macOS Host)

**On macOS (Host):**
```sh
# 1. Build the ScreenCaptureKit helper and Rust host (once)
(cd apps/macos-viewer && swift build -c release)
cargo build --release -p quickmote-m2

# 2. Start the macOS host bound to its Tailscale IP (copy the printed TLS SHA-256 fingerprint)
cargo run --release -p quickmote-m2 -- host \
  --bind <mac-tailscale-ip>:4433 \
  --source macos --input macos --encoder videotoolbox \
  --width 2560 --height 1440 --fps 60
```

**On Ubuntu/Linux (Client):**
```sh
# 1. Install GTK4 Python bindings & FFmpeg (once on Ubuntu)
sudo apt update && sudo apt install -y python3-gi gir1.2-gtk-4.0 ffmpeg

# 2. Build quickmote-m2 (once)
cargo build --release -p quickmote-m2

# 3. Connect to the Mac host with the native GTK4 viewer (English or Polish HUD)
cargo run --release -p quickmote-m2 -- client \
  --connect <mac-tailscale-ip>:4433 \
  --fingerprint <sha256-hex-from-mac-host> \
  --render linux-window --input-mode auto-translate --lang pl
```

### Direction 2 — Control Ubuntu from Mac (M2–M4: macOS Client → Ubuntu Host)

**On Ubuntu/Linux (Host):**
```sh
cargo run --release -p quickmote-m2 -- host \
  --bind <ubuntu-tailscale-ip>:4433 \
  --source wayland --unattended --input auto --encoder auto
```

**On macOS (Client):**
```sh
(cd apps/macos-viewer && swift build -c release)
cargo run --release -p quickmote-m2 -- client \
  --connect <ubuntu-tailscale-ip>:4433 \
  --fingerprint <sha256-hex-from-ubuntu-host> \
  --render macos-window --input-mode auto-translate --lang pl
```

### Local M5 Verification Commands
```sh
cargo run --release -p quickmote-m2 -- verify-macos --text
cargo run --release -p quickmote-m2 -- verify-macos --json
python3 apps/linux-viewer/quickmote_linux_viewer.py --self-test
apps/macos-viewer/.build/release/QuickmoteMacCapture --self-test
proofly run
```
