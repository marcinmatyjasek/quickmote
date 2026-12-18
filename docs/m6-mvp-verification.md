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

Live playback remains **UNVERIFIED**. To confirm the change, repeat the same video and tab switches at 1920 × 1200 on the Ubuntu host and macOS viewer over the same Tailscale path, changing only the host build. Compare display FPS, P95/P99 frame intervals and the increase in stalls and dependency drops over equal durations.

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
| Live cross-host Ubuntu ↔ Mac Tailscale sessions | **UNVERIFIED** | Requires two online Tailscale peers |
| Live RustDesk head-to-head comparison & camera latency | **UNVERIFIED** | Requires both hosts, RustDesk, and high-speed camera |
| Locked-screen unlock, headless & post-reboot OS transitions | **UNVERIFIED** | Requires non-destructive dedicated test hosts; FileVault pre-boot unlock is a confirmed macOS limitation |
| Packaged desktop tray/main-window shell & idle daemon metrics | **UNVERIFIED** | Requires full desktop app shell & installer packaging |

## Honest `UNVERIFIED` Items

The following items cannot be claimed from local single-host loopback runs and remain explicitly marked **`UNVERIFIED`**:

1. **Live cross-host Ubuntu ↔ macOS Tailscale sessions (both directions):** End-to-end streaming, input, clipboard, reconnect, and restoration across a real Tailscale tailnet require both physical machines online simultaneously.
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
