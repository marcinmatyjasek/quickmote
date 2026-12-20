# Quickmote — Agent Instructions

Write all repository artifacts in **English** (documentation, code, comments, tests, commit messages, and check descriptions). Preserve planned English and Polish UI localization.

## Finding task context

- Check the local untracked `REQUIREMENTS.md` and `IMPLEMENTATION_PROMPT.md` (excluded via `.git/info/exclude`) for milestone scope, technical decisions, and constraints. Read only the sections relevant to the assigned milestone or task.
- Product overview, prerequisites, and user-facing commands belong in `README.md` once added.

## Repository and tooling boundaries

- **Private repo & local-only verification:** GitHub Actions must stay disabled while the repository is private. Do not create `.github/workflows/` files, configure hosted CI/CD, or trigger remote builds.
- **No private data in Git:** Never commit `REQUIREMENTS.md`, `IMPLEMENTATION_PROMPT.md`, credentials, private keys, device IDs, Tailscale IPs/hostnames, personal home-directory paths, or raw diagnostics.
- **Proofly changes require prior approval:** Use existing Proofly capabilities and Quickmote-local Command Checks (`scripts/proofly/`). Do not modify Proofly itself (including plugins or experiments) without the owner's explicit prior approval for that specific change. Report any Proofly gaps instead.
- **OS safety:** Preserve local sign-in, OS security, and open apps on test hosts. Ask before disruptive actions (signing out, rebooting, changing system services).

## Local verification

Run the `local` Gate at the end of an implementation or fix (no pre-commit hook gate is configured):

```sh
proofly run
```

Checks configured in `proofly.config.json`:

- `repo-hygiene` — enforces repository boundaries (no GitHub Actions workflows, local-only docs, machine paths, private Tailscale addresses, or secrets).
- `rust-bypass` — scans added Rust lines for `#[ignore]` and unexplained `#[allow(...)]` (add `// -- <reason>` on the same or preceding line when genuinely needed).
- `format` — `cargo fmt --all -- --check`
- `clippy` — `cargo clippy --workspace --all-targets --message-format=json -- -D warnings`
- `test` — `cargo test --workspace`
- `rust-doc` — `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps`
- `m0-verify` — runtime M0 deliverables & Change Goal verification (`scripts/proofly/m0-verify.mjs`, runs after all core checks pass)
- `m1-verify` — runtime M1 capture/media/benchmark deliverables & Change Goal verification (`scripts/proofly/m1-verify.mjs`, runs after all core checks pass)
- `m1-ubuntu-live` — warning-mode live Ubuntu 5-state capture & H.264 verification (`scripts/proofly/m1-ubuntu-live.mjs`; reports `UNVERIFIED` honestly on non-Ubuntu hosts)
- `m2-verify` — runtime M2 protocol/decoder/QUIC/viewer deliverables & Change Goal verification (`scripts/proofly/m2-verify.mjs`, runs after all core checks pass)
- `m3-verify` — runtime M3 input-control/keymap/QUIC/viewer/click-latency deliverables & Change Goal verification (`scripts/proofly/m3-verify.mjs`, runs after all core checks pass)
- `m4-verify` — runtime M4 in-process VideoToolbox/quality/adaptive/impairment/matrix/RustDesk-comparison deliverables & Change Goal verification (`scripts/proofly/m4-verify.mjs`, runs after all core checks pass)
- `large-screen-verify` — runtime `5120 × 1440` large-screen QUIC transport, hardware HEVC VideoToolbox (`>= 60 FPS` loopback & MVP click latency), quality/Wayland/Swift HEVC suites, and before/after benchmark verification (`scripts/proofly/large-screen-verify.mjs`, runs after all core checks pass)
- `m5-verify` — runtime M5 macOS host (`ScreenCaptureKit` capture, `CGEvent` input injection, Linux-to-macOS keymap/Polish translation, native Linux GTK4 viewer, live `verify-macos`, M5 docs) & Change Goal verification (`scripts/proofly/m5-verify.mjs`, runs after all core checks pass)
- `m6-verify` — runtime M6 Complete MVP (persistent/portable mutual-TLS identity, single-use pairing, trust/permissions/revocation, 2-min auto-reconnect & host state restoration, QUIC clipboard sync, Tailscale peer catalog, MVP CLI & live `verify-mvp`, M6 docs) & Change Goal verification (`scripts/proofly/m6-verify.mjs`, runs after all core checks pass)
- `stream-quality-verify` — runtime real-path streaming quality verification (`scripts/proofly/stream-quality-verify.mjs`: lazy-serve post-auth `Welcome` negotiation, native-resolution GUI builders, auto bitrate scaling, `ClientBackpressure` ABR isolation, Linux FFmpeg HEVC decoder args, and honest cross-host `UNVERIFIED` reporting)
- `linux-gestures-verify` — runtime Linux-to-macOS trackpad gestures verification (`scripts/proofly/linux-gestures-verify.mjs`: 2-slot and multi-slot evdev capture, fullscreen activation, GTK4 pinch/swipe anchor synthesis, macOS staggered-lift planning, end-to-end Python→`QM3T`→Rust contract, EN/PL Linux HUD/app diagnostics, and honest dual-host `UNVERIFIED` reporting)

Treat `UNVERIFIED` honestly — report it with the reason instead of treating it as a pass.

<!-- proofly:begin -->

## Proofly verification

Before feature or fix work, capture the user's request as a Change Goal with `proofly goal set "<request>" --criterion "<observable outcome>"`. Repeat --criterion for each outcome. Check `proofly goal show` first to preserve existing criteria.
For a recorded bug, inspect the human's handoff with `proofly record show <id>`. Use `proofly record show <id> --test-stub` to turn the reproduction into a regression test.
After the final Run, use `proofly goal verify` for the Change Goal. Report verification gaps, missing Evidence and the next Check needed, even when the Gate passes.

This project is verified by Proofly. When you finish a change, before you report back:

1. Run the Gate: the `run` MCP tool, or `proofly run`.
2. If a Check is FAIL or UNVERIFIED, read the Agent Report (`report` with `issue: <n>` / `proofly report --issue <n>`; for Studio `proofly:ref …`, `report` with `reference` / `proofly report --ref "<line>"`).
3. Iterate on fixes with targeted Checks — `trial` (`proofly trial <id>`) or `run` with `only` (`proofly run --only <id>`) — instead of running the full Gate after every edit.
4. Once targeted Checks pass, run the full Gate once at the end to confirm and catch regressions.
5. Stop at the fix-attempt limit (`agent.maxFixAttempts`, default 3) and hand the change over with what you could not fix.

Rules:

- Add an `auto` Check only with a rationale (`checks` in `run`).
- Extend an existing Scenario before adding a new one (`agent.maxNewScenarios`, default 3).
- Never weaken Checks or `proofly.config.json` to get a PASS. Waivers are for humans.
- Use the `configure` MCP tool (or `proofly suggest` / `proofly plugin` / `proofly reorder`) for setup and `baseline` (`proofly baseline`) for visual baseline requests.
- For setup/onboarding, drafting Requirements, or migrating E2E tests, load the matching Proofly skill (`proofly-setup`, `proofly-specs`, `proofly-migrate-e2e`).

<!-- proofly:end -->
