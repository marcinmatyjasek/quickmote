# Milestone M0 — Host Feasibility & Baseline Report

This report records the Milestone M0 environment baseline, capability probe results, five-state session feasibility matrix, blockers, and next experiments for Quickmote's two target host platforms:

- **`<mac-host>`** (local Apple Silicon development machine; future macOS host target in **M5**): **Confirmed baseline** via read-only OS inspection and live `quickmote-probe` execution.
- **`<ubuntu-host>`** (primary Linux host target in **M1**): **Internals `UNVERIFIED`** in M0 due to lack of non-interactive remote access; only Tailscale peer reachability and path RTT were observed from `<mac-host>`.

All host-identifying details, personal paths, device IDs, and tailnet addresses are intentionally omitted.

---

## Confirmed Observations

### 1. macOS Host Baseline (`<mac-host>`)

- **OS & Architecture:** macOS 27.2.1 (`26B131`, `arm64`).
- **Hardware:** Apple M4 Pro (`Mac16,7`), 48 GiB unified memory, 20-core GPU (Metal 4).
- **Display:** 1 active external display (`5120x1440 @ 120 Hz`).
- **Security & Power Configuration:**
  - **FileVault:** Enabled (**On**).
  - **Wake for network access (`womp`):** Enabled (`1`).
- **System Frameworks & Local Tools:**
  - Present macOS frameworks: `VideoToolbox.framework`, `ScreenCaptureKit.framework`, `CoreGraphics.framework`, `CoreMedia.framework`, `Metal.framework`, `ApplicationServices.framework`.
  - Hardware H.264 encoder availability: `h264_videotoolbox` confirmed via local `ffmpeg`.
  - Comparative benchmark baseline app: RustDesk is installed locally for future M4 latency/quality benchmarking.
- **Developer & Verification Toolchain:**
  - Rust: `rustc 1.99.0`, `cargo 1.99.0`, `rustfmt 1.10.0-stable`, `clippy 0.1.99`, `cargo-nextest 0.9.154`.
  - Apple & media tooling: Swift `6.2.4`, `clang`, `xcodebuild`, `ffmpeg`.
  - Proofly CLI: Healthy (`proofly doctor` passed).

### 2. Live `quickmote-probe` Results (`<mac-host>`)

Running `cargo run -p quickmote-probe -- --text` and `--json` on `<mac-host>` confirmed the following read-only capability checks without triggering OS permission prompts:

| Capability ID | Status | Confirmed Observation | Caveat / Scope |
| --- | --- | --- | --- |
| `display.outputs` | `confirmed` | 1 active display detected via `system_profiler` | Active display presence does not confirm locked or headless capture |
| `encoder.videotoolbox` | `unknown` | `VideoToolbox.framework` bundle present on disk | Framework presence does not confirm live H.264 encode/decode throughput or latency; requires M5 runtime verification |
| `capture.screencapturekit` | `unknown` | `ScreenCaptureKit.framework` bundle present on disk | Framework presence does not establish live capture or session behavior; requires M5 runtime verification |
| `permission.screen_recording` | `confirmed` | Non-prompting `CGPreflightScreenCaptureAccess` returned granted in the current terminal session | The future signed Quickmote app bundle will require its own TCC Screen Recording grant in M5 |
| `permission.accessibility` | `confirmed` | Non-prompting `AXIsProcessTrusted` returned trusted in the current terminal session | The future signed Quickmote app bundle will require its own TCC Accessibility grant in M5 |
| `network.tailscale` | `confirmed` | Standalone macOS Tailscale (`io.tailscale.ipn.macsys` v1.106.5) with active Network System Extension | Homebrew `tailscale` CLI (`1.104.7`) currently precedes the app-bundled CLI on `PATH` |

### 3. Network Path Observation Toward Target Ubuntu Host (`<ubuntu-host>`)

From `<mac-host>`, Tailscale status and `tailscale ping` confirmed:

- **Peer availability:** 1 online, active Linux peer (`<ubuntu-host>`) on the tailnet.
- **Transport path:** **Direct** peer-to-peer Tailscale path observed (no DERP relay on the observed packets).
- **Observed RTT:** `20–23 ms` across 3 consecutive packets (`34 ms` on the initial probe packet).
- **Target context:** Because the MVP click-to-display latency target is `< 30 ms` P50, a `20–23 ms` base network RTT leaves minimal headroom for capture, encode, decode, and render. Network conditions must be re-measured on a controlled home LAN in M2 and M4.

---

## Target Ubuntu Host (`<ubuntu-host>`) — `UNVERIFIED`

All internal hardware, OS, desktop, media, and security properties of `<ubuntu-host>` are **`UNVERIFIED`** in M0 because:

1. No authorized non-interactive SSH alias is configured from `<mac-host>` to `<ubuntu-host>`.
2. The Linux peer does not advertise Tailscale SSH (`sshHostKeys: false`).

Specifically, the following `<ubuntu-host>` internals remain **`UNVERIFIED`**:

- Ubuntu release and kernel version
- Desktop environment and display server (Wayland vs. X11)
- Connected physical displays vs. headless connector state (`/sys/class/drm`)
- GPU vendor/model and `/dev/dri/renderD*` node availability and permissions
- Hardware H.264 encode capability (VA-API via `vainfo` or NVIDIA NVENC via `nvidia-smi`)
- Capture and input stack (`pipewire`, `xdg-desktop-portal`, portal backends, `gnome-remote-desktop` / `grdctl`, `/dev/uinput`)
- Installed Rust toolchain (`rustc`, `cargo`)
- Full-disk encryption / boot unlock requirements and autologin / display manager configuration

### Reproducible Probe Procedure for `<ubuntu-host>`

On `<ubuntu-host>` (inside an active graphical desktop session, and optionally again via SSH or locked/headless state), clone or copy this repository and run:

```sh
cargo run -p quickmote-probe -- --text
cargo run -p quickmote-probe -- --json
```

Before running, install `libva-utils` (`vainfo`) and `pciutils` (`lspci`) if missing so hardware H.264 encode and GPU inspection can return `confirmed` or `unavailable` instead of `unknown`. Save the sanitized JSON output to update the M1 baseline.

---

## Feasibility Matrix Across Host Session States

Status vocabulary matches `quickmote-probe`:

- **Capture / Input:** `confirmed`, `unavailable`, `missing_permission`, `unknown`
- **Local confirmation on reconnect:** `not_required`, `required`, `unknown`, `not_applicable`
- **Epistemic basis:** `observed` (directly observed in M0) vs. `hypothesis` (untested platform expectation)

### Target Ubuntu Host (`<ubuntu-host>` — M1)

| Host Session State | Capture | Input Permissions | Local Confirmation on Reconnect | Basis | Milestone | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **Active desktop** (`active_desktop`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M1 | Host internals are `UNVERIFIED`. On Wayland, capture and input depend on `xdg-desktop-portal` (`ScreenCast` + `RemoteDesktop`) and PipeWire; whether a persisted `restore_token` avoids repeated local prompts must be verified live. |
| **Locked screen** (`locked_screen`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M1 | Wayland compositors and user portals typically pause or restrict capture and synthetic input while locked; whether unlock works unattended depends on compositor / `gnome-remote-desktop` vs. portal architecture. |
| **No signed-in user** (`no_signed_in_user`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M1 | User-level PipeWire and `xdg-desktop-portal` sessions do not exist without a signed-in user; system-level GDM remote login (`gnome-remote-desktop` system mode) requires M1 verification. |
| **Startup after reboot** (`post_reboot_pre_login`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M1 | No user desktop session is active after reboot prior to sign-in. Disk encryption (LUKS), display manager remote login, and autologin policies are `UNVERIFIED` on `<ubuntu-host>`. |
| **Operation without a monitor (headless)** (`headless_no_monitor`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M1 | Requires checking whether the compositor creates a virtual output (e.g., via Mutter/Wayland virtual monitor or `gnome-remote-desktop`) or needs an HDMI/DisplayPort dummy plug. |

### macOS Host (`<mac-host>` — M5)

| Host Session State | Capture | Input Permissions | Local Confirmation on Reconnect | Basis | Milestone | Notes |
| --- | --- | --- | --- | --- | --- | --- |
| **Active desktop** (`active_desktop`) | `unknown` | `unknown` | `unknown` | `observed` (prereqs) / `hypothesis` (runtime) | M5 | `ScreenCaptureKit.framework`, `VideoToolbox.framework`, 1 active display, and terminal-session TCC preflight are confirmed, but the future signed Quickmote app bundle needs its own Screen Recording and Accessibility TCC grants and live capture/input verification (including periodic macOS Screen Recording re-consent prompts). |
| **Locked screen** (`locked_screen`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M5 | macOS generally restricts `ScreenCaptureKit` capture and synthetic input injection while the screen is locked; lock-screen frame and unlock behavior must be tested explicitly in M5. |
| **No signed-in user** (`no_signed_in_user`) | `unavailable` | `unavailable` | `required` | `hypothesis` | M5 | `ScreenCaptureKit` and user-level Accessibility grants operate inside a signed-in Aqua GUI session; local interactive sign-in is required before user-session agents can run. |
| **Startup after reboot** (`post_reboot_pre_login`) | `unavailable` | `unavailable` | `required` | `observed` (FileVault On) / `hypothesis` (agent lifecycle) | M5 | FileVault is confirmed **On** on `<mac-host>`, which blocks booting into macOS networking/Tailscale and any user GUI session until local pre-boot unlock. Even after unlock, user capture/input requires interactive sign-in. |
| **Operation without a monitor (headless)** (`headless_no_monitor`) | `unknown` | `unknown` | `unknown` | `hypothesis` | M5 | `<mac-host>` currently has 1 external display attached; headless capture without a physical monitor (e.g., virtual display vs. hardware dummy plug) has not been exercised and requires M5 verification. |

---

## Hypotheses

The following statements are **unverified hypotheses** and must not be treated as confirmed behavior until exercised in M1–M5:

1. **Ubuntu active-session Wayland pipeline (M1):** If `<ubuntu-host>` runs GNOME on Wayland with PipeWire and `xdg-desktop-portal`, `ScreenCast` + `RemoteDesktop` with a persisted `restore_token` may allow unattended reconnection inside an unlocked desktop session after one-time local consent.
2. **Ubuntu hardware H.264 encoding (M1):** `<ubuntu-host>` likely exposes a hardware H.264 encoder via VA-API (Intel/AMD) or NVENC (NVIDIA), enabling low-latency encoding with low CPU load; software H.264 fallback remains a contingency if unavailable.
3. **Ubuntu headless & locked-screen limits (M1):** Standard user-session portals likely pause or block capture on a locked screen and cannot run before login; supporting headless operation may require virtual monitor support in the compositor or a hardware dummy plug, and post-reboot unattended access may require either GDM/system-level remote login or explicit non-goal documentation.
4. **macOS active-session pipeline (M5):** A signed Quickmote app bundle with Screen Recording and Accessibility grants can capture via `ScreenCaptureKit`, encode via `VideoToolbox` (`h264_videotoolbox`), and inject input via `CGEvent` in an unlocked desktop session, subject to macOS periodic Screen Recording consent renewals.
5. **macOS headless & locked-screen limits (M5):** Without a physical monitor, macOS may stop delivering frames or lower GPU compositing capability unless a virtual display API or hardware dummy plug is active; locked-screen capture and unlock injection are expected to be restricted by macOS security boundaries.
6. **Home LAN transport latency (M2/M4):** The `20–23 ms` RTT observed over Tailscale during M0 may reflect non-LAN or Wi-Fi hops; a direct Ethernet/home-LAN Tailscale path is expected to yield substantially lower base RTT, making the `< 30 ms` P50 click-to-display target feasible.

---

## Blockers & Missing Prerequisites

1. **No non-interactive access to `<ubuntu-host>` (M0/M1 blocker):** Neither an SSH alias nor Tailscale SSH (`sshHostKeys: false`) is available from `<mac-host>`. Running `quickmote-probe` and executing M1 experiments on `<ubuntu-host>` requires either local execution on `<ubuntu-host>` or owner-authorized SSH setup.
2. **FileVault enabled on `<mac-host>` (M5 architectural constraint):** FileVault **On** prevents unattended cold-reboot access prior to local disk unlock. Quickmote must document this honestly rather than promising cold-reboot unattended access on FileVault-protected Macs (and should not disable FileVault).
3. **Future signed macOS app bundle TCC identity (M5 prerequisite):** Terminal-session TCC grants observed in M0 do not transfer to the future Quickmote `.app` bundle. M5 requires a signed bundle (or stable ad-hoc/developer signing identity) and explicit user grants for Screen Recording and Accessibility.
4. **Tailscale CLI version skew on `<mac-host>` (minor operational note):** Homebrew `tailscale` (`1.104.7`) precedes the Standalone app-bundled CLI (`1.106.5`) on `PATH`. While `tailscale status` and `tailscale ping` succeeded in M0, future automation should be aware of potential CLI/daemon version drift.
5. **Observed Tailscale RTT proximity to MVP latency target (M2/M4 risk):** Observed `20–23 ms` RTT (`34 ms` initial) leaves tight latency budget for a `< 30 ms` P50 end-to-end target; controlled home-LAN measurement is required before drawing latency conclusions.

---

## Pending M1 & M5 Experiments

### Concrete First Experiment for M1 (`<ubuntu-host>`)

1. **Capture ground-truth host inventory:** Run `cargo run -p quickmote-probe -- --text` and `--json` directly on `<ubuntu-host>` (with `vainfo` and `lspci` installed) inside an active desktop session. Record OS version, display server (Wayland vs. X11), GPU/render node, VA-API/NVENC H.264 status, PipeWire/portal/`grdctl` availability, and physical display connectors.
2. **Validate active-session capture + hardware H.264 encode:** Build and run a minimal M1 capture-and-encode prototype on `<ubuntu-host>` to measure real frame rate, encode latency, and CPU/GPU usage.
3. **Test `restore_token` and headless virtual-monitor reconnection:** Verify whether disconnecting and reconnecting inside an active session succeeds without a repeat local prompt, and test capture/input behavior with no physical monitor attached (compositor virtual monitor vs. dummy plug).

### Remaining M1 Experiments (`<ubuntu-host>`)

- **Locked screen (`locked_screen`):** Verify whether active capture survives screen lock, whether a fresh connection can see the lock screen, and whether remote keyboard/mouse input can unlock the session.
- **No signed-in user & post-reboot (`no_signed_in_user`, `post_reboot_pre_login`):** Check whether LUKS or login-manager barriers exist on `<ubuntu-host>`, and determine whether system-level remote login (or documented scope boundaries) is feasible without weakening OS security.
- **Controlled LAN network baseline (M2/M4 handoff):** Measure direct Tailscale RTT and QUIC transport jitter between `<mac-host>` and `<ubuntu-host>` on the same home LAN.

### Pending M5 Experiments (`<mac-host>`)

- **Signed app bundle TCC onboarding:** Verify Screen Recording (`ScreenCaptureKit`) and Accessibility (`CGEvent`) permission flows for the Quickmote macOS app bundle, including behavior across restarts and macOS periodic re-consent prompts.
- **Live capture + VideoToolbox H.264 pipeline:** Measure `ScreenCaptureKit` → `VideoToolbox` encode latency and throughput at native/scaled resolutions (`5120x1440 @ 120 Hz` source display).
- **Locked screen & headless operation:** Test capture and input behavior across screen lock/unlock transitions and with the external display disconnected (evaluating virtual display options vs. dummy plug).
- **Post-reboot & wake behavior:** Document exact wake-on-network (`womp=1`) and FileVault pre-boot lock boundaries for `<mac-host>` users.
