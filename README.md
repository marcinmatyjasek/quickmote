# Quickmote

Quickmote is a low-latency, peer-to-peer remote desktop app for macOS and Linux built with Rust, Swift, and Python. It streams hardware-accelerated H.264 and HEVC over QUIC on [Tailscale](https://tailscale.com/docs/how-to/quickstart), syncs clipboard text, and reconnects in one click. It needs no separate account and collects no telemetry.

[Install](#install-quickmote) · [Pair](#pair-your-computers) · [Architecture](#architecture) · [Benchmarks](#benchmarks) · [Troubleshoot](#troubleshooting)

![Quickmote desktop app on macOS showing sample devices and host status](docs/media/macos.png)

## Install Quickmote

Install the app on **both computers**. The **host** shares its desktop and the **viewer** controls it. Both installers bundle the compiled Quickmote engine. You don't need Rust, Cargo, or a terminal.

| System                            | Installation                                                                                                                            | When sharing this computer                                              |
| --------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------- |
| macOS 13 or later (Apple silicon) | Open `Quickmote.dmg` and drag Quickmote to **Applications**.                                                                            | Allow **Screen Recording** for video and **Accessibility** for control. |
| Linux (64-bit Intel or AMD)       | Open `quickmote-amd64.deb` in your software installer and select **Install**. Keep the computer online while it downloads dependencies. | Use GNOME on Wayland and select the screen when prompted.               |

**macOS development builds:** local Mac packages use an Apple Development signature and aren't notarized by Apple, so Gatekeeper may block the first launch. To open a trusted test build without using the terminal, open **System Settings → Privacy & Security** and select **Open Anyway** (see [Apple's Gatekeeper guide](https://support.apple.com/en-us/102445)). The Linux package is tested on Ubuntu 24.04.

## Pair your computers

Connect both computers to the same [Tailscale network](https://tailscale.com/docs/how-to/quickstart). If Tailscale isn't ready, Quickmote guides you through **Install Tailscale**, **Sign in to Tailscale**, and **Check again**.

1. **Host** · Choose **Share this computer** or **Pairing code**, review permissions, and select **Allow access and show code**.
2. **Viewer** · Choose **Connect to another computer** and select the host, or click **Pair** beside its name. Enter the code, or paste the host's **Copy pairing link** value into the same field.
3. **Host** · Compare the name and code on both screens. If they match, select **Codes match. Activate code**.
4. **Viewer** · Select **Pair and connect**. Once the remote desktop appears, type in the test field to verify control.

> Keep the code and link private. Anyone on your network with an active code can pair. Each code works once, expires in five minutes, and is invalidated when you generate another.

## Overview of access and permissions

Switch between English and Polish in **Settings**.

- **Verify reconnect early.** Before leaving the host, click **Disconnect** on the viewer, then **Connect** beside the saved computer.
- **Keep the host available.** Leave it awake, signed in, and running Quickmote. Closing the window keeps macOS in the menu bar; on Linux, enable **Keep Quickmote running in the background**.
- **Start automatically.** Turn on **Settings → Start sharing at login** on the host (click **Save Settings** on Linux) to start sharing after you sign in.
- **Stop or limit sharing.** Turn off **Incoming access** on the host, or open a device's **…** menu for **Permissions** or **Revoke Access**.
- **Trackpad gestures.** On Mac and Linux, **Settings → Remote desktop → Capture trackpad gestures in sessions** is on by default. Change it on the computer with the trackpad and click **Save Settings** on Linux. Turning it off keeps two-finger scrolling available. Quickmote respects your saved choice and still needs the required system permissions.
- **Connect as a guest.** Enable portable mode on the viewer before pairing (leave **Remember Pairing in Portable Mode** off on Mac; click **Save Settings** on Linux) so no client credentials are written to disk.

## Seamless Apps and platform capabilities

Quickmote integrates **Seamless Apps** alongside ordinary Remote Desktop in the same single installer on macOS and Linux. Users who only use Remote Desktop experience no extra prompts, no background application scanning, and unchanged pairing and wire compatibility with earlier Quickmote releases.

- **Guided access presets.** Grant access using `My Devices`, `Desktop Only`, `Apps Only`, `Selected Apps`, `View Only`, or `Custom` presets stored in a rollback-safe `access-policy.json` sidecar. Apps-only and Selected-Apps peers never receive legacy Desktop view rights.
- **Catalog, launch policies, and native windows.** Search, pin, and launch authorized applications, manage named workspaces, and use per-window reconnect dimming that clears automatically on the first fresh frame. Pressing `Command+Q` on a focused macOS remote window targets only that remote window without quitting Quickmote or sibling sessions.

### Working while someone is at the host

Update Quickmote on both computers and launch the application from **Apps**. **Remote Desktop** shares the physical desktop, including its mouse and keyboard. An Apps window fits the first video frame without cropping and skips automatic synchronization with the host's desktop clipboard. If Quickmote cannot set up app capture, it stops the launch without sharing the desktop.

When viewing a Linux app on a Mac, drag a window edge to give the app more space. After a short pause, Quickmote resizes the private Linux display to match the Mac window's content area, up to 2560 × 1600. The running app can rearrange its content without restarting. This requires an updated host and viewer with input control enabled. Older hosts keep the original aspect ratio.

- **Linux host** — Each launch uses a separate virtual display, input devices and D-Bus session. On Ubuntu, install the host dependencies with `sudo apt install xvfb weston xwayland libxtst6 dbus-daemon`. Recognized Chromium and Electron apps and native Firefox use temporary profiles to avoid activating the local browser. Sign-ins and preferences in these profiles are temporary. Apps that require a specific desktop session or only support one instance may fail to open.
- **Mac host** — Remote Desktop supports macOS 13+. For Seamless Apps use macOS 14.2+ with Screen Recording and Accessibility permissions. By default (`--app-input-mode background`), Quickmote requests a background launch and routes clicks, drag, scroll, and typing directly to the captured window without moving the Mac cursor, though some apps ignore hover while unfocused. Switch **Seamless App Control** to **Full control** (`--app-input-mode foreground`) in Preferences when you need hover, tooltips, or menus and are not using the Mac cursor simultaneously. The Mac still has one shared login; avoid simultaneous work in the same app.

Both modes run with the signed-in user's access to files. Separate app windows do not provide separate user accounts.

Linux app sessions use the viewer's local pointer when the host package includes a matching Weston module. Otherwise the app draws the pointer in the video and the viewer hides its own. Remote Desktop keeps its separate cursor setting.

When building the Linux package, install `pkg-config` and the target Weston development headers (for example, `libweston-13-dev` on Ubuntu 24.04) before running `scripts/build-deb.sh`. The script builds a cursor module for each available Weston major version.

## Architecture

![Inside a Quickmote session](docs/media/session.svg)

- **Rust core (`crates/`)** handles QUIC datagrams and reliable streams, selective retransmission (NACK), adaptive burst pacing, hardware codecs, mutual-TLS pairing, and trust management.
- **macOS app (`apps/macos-viewer/`)** uses SwiftUI, ScreenCaptureKit, in-process VideoToolbox, and an in-process viewer window so macOS TCC permissions apply cleanly to `CGEventTap`.
- **Linux app (`apps/linux-viewer/`)** uses Python with GTK 4, PipeWire/XDG Portal capture, in-process GStreamer NV12 decoding, and `evdev` multi-touch gestures.

Read [Architecture and engineering notes](docs/architecture.md) for the crate map and the five hardest transport, codec, permission, and gesture problems solved in the codebase.

## Benchmarks

| Scenario | Measured result |
| --- | --- |
| Ubuntu → Mac over direct Tailscale (1920 × 1200, 60 Hz, NVENC HEVC → VideoToolbox) | **34.1 ms** click-to-decoded-frame P50 (150/150 clicks; initial path RTT 20 to 23 ms) |
| macOS ScreenCaptureKit host capture (2560 × 1440) | **1.48 ms** capture P50 |
| Apple Silicon loopback (2560 × 1440, 60 Hz, H.264) | **60.6 FPS**, 0 dropped frames, **16.6 ms** click P50, **73 MB** RSS |
| Apple Silicon ultrawide loopback (5120 × 1440, hardware HEVC) | **88.8 FPS** unpaced, **16.5 ms** click P50, **17.0 ms** click P95 at 60 Hz |

Loopback results exclude the physical display, input devices, and network path. See [Benchmark results](docs/benchmarks.md) for test hardware and methodology.

## Troubleshooting

| What you see                          | What to try                                                                                                                                      |
| ------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| The host is missing                   | Check Tailscale on both computers and click **Check again**. Use a pairing link or enter the host address under **Advanced**.                    |
| **On network** but no desktop         | Tailscale sees the host. Confirm Quickmote is running there with **Incoming access** turned on.                                                  |
| The code fails                        | Confirm the host activated the latest code. If it expired, generate a new one and compare both screens again.                                    |
| You can see the screen but can't type | Check the device's **Permissions** on the host. On macOS, check **System Settings → Privacy & Security → Accessibility**.                        |

Shortcuts: **Control+Option+F** (Mac) or **Ctrl+Alt+Shift+F** (Linux) toggles full screen; **Control+Option+D** (Mac) or **Ctrl+Alt+Shift+S** (Linux) opens diagnostics.

## License

Quickmote is released under the [MIT License](LICENSE).

[Architecture & engineering notes](docs/architecture.md) · [Benchmark results](docs/benchmarks.md) · [Developer guide](docs/development.md)

## Versioning and releases

Quickmote uses a single numeric version in [Cargo.toml](Cargo.toml) for Rust, macOS and Linux. Each pull request to `main` increments the patch version by default, including documentation changes. Apply one label, `minor` or `major`, to start a new series. The protocol version is independent.

For branches in this repository the version bot updates the manifest and lockfile together. For forks, Dependabot, or a manual update, run the following from the repository root with Python 3.11+ and include both files in the PR. Replace `patch` with the selected label. Update your branch from `main` first if another PR landed.

```sh
git fetch origin main
python3 scripts/version.py bump patch --base origin/main
python3 scripts/version.py check patch --base origin/main
cargo metadata --locked --format-version 1 > /dev/null
```

If `origin` is a fork, use the upstream remote for both the fetch and the base. Running the command twice against the same base gives the same version. Resolve any version conflicts before rerunning it. A PR must pass `version-check` and `ci-check` against current `main`.

The bot runs trusted base code, reads only the two version files from the PR, and commits only if the head SHA still matches. GitHub may require approval to run checks after a built-in token updates a PR. For unattended runs, install a GitHub App on this repository with Contents read/write, set the Actions variable `VERSION_APP_CLIENT_ID` and store its key in the Actions secret `VERSION_APP_PRIVATE_KEY`. See [GitHub's trigger rules](https://docs.github.com/en/actions/how-tos/write-workflows/choose-when-workflows-run/trigger-a-workflow).

### Review each release

GitHub Actions runs `version-check`, `Linux` and `ci-check` on Ubuntu. Run `scripts/verify-macos.sh --dmg` on Apple silicon before pushing to test Swift, Rust, pairing and the packaged Mac app.

On each push to `main`, `release.yml` runs the same Ubuntu checks and retains the tested `linux-amd64` artifact for seven days. The local Mac agent builds the matching DMG and prepares the GitHub release draft. A green Release run confirms the Ubuntu checks. Inspect the draft for both installers and `SHA256SUMS` before publishing.

### Build a macOS installer manually

On an Apple silicon Mac with Swift, Rust, FFmpeg, Python 3.11+ and `jq`, build from a trusted release commit. The following commands use the latest merged version without switching branches or including local edits.

```sh
git fetch origin main
scripts/build-local-release.sh origin/main
```

The script checks the version bump, runs the macOS tests, builds an ad hoc signed DMG and tests the mounted app. It prints a new directory under `dist/local/` containing `Quickmote.dmg` and `SHA256SUMS`. This path needs no GitHub runner or signing credentials.

To include the tested Debian installer, use `scripts/build-local-release.sh <commit> <release-run-id>` with an authenticated GitHub CLI. Use the commit and numeric ID from the same **Release** run on `main`. The script checks Ubuntu verification, the artifact digest and package metadata before including the DEB. The manual build keeps all output local. Check for an existing draft before preparing one manually.

### Automatically prepare release drafts on a Mac

Maintainers can opt in by running `scripts/install-release-agent.sh` once as the signed-in user on an Apple silicon Mac. This gives code merged into Quickmote's `main` branch permission to run as that user. Install only on a trusted build machine. The agent uses the local GitHub CLI account with release write access, Homebrew tools and Rust from rustup.

The LaunchAgent checks at login and every five minutes while the Mac is awake. It starts with the current tip of `main` and catches up on later merges after sleep. Once Ubuntu verification passes, it downloads the Linux artifact and builds and tests a DMG from the same commit. The Linux artifact must still be available. The agent uploads both packages and `SHA256SUMS` to an unpublished draft and checks the uploaded digests. It never publishes, replaces assets or creates tags.

The agent runs installed copies of the scripts in a separate repository under `~/Library/Application Support/QuickmoteRelease`. Check `agent.log`, `last-build.log` and `state.json` there for progress or failures. Pending commits are checked again on the next run. Verified packages are cached by commit for upload retries. A successful check exits until the next interval.

Inspect the agent with `launchctl print "gui/$(id -u)/io.quickmote.local-release"`. To uninstall or update it, wait for any active build to finish, then run the following commands. Reinstall from a reviewed checkout to pick up script changes.

```sh
agent="$HOME/Library/LaunchAgents/io.quickmote.local-release.plist"
launchctl bootout "gui/$(id -u)" "$agent" && rm "$agent"
```

### Publish a reviewed release

The draft contains an ad hoc signed, unnotarized DMG and an unsigned DEB. Before publishing, [prepare the signed Mac release](docs/development.md#prepare-a-mac-release), sign the Linux distribution, replace the test artifacts, regenerate the checksums, and review the notes. Verify installation, pairing, revocation and reconnect in both directions on real desktops. An administrator publishes the draft manually. The protected tag is created at publication from the tested commit.
