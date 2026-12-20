# Quickmote

- Read only the task-relevant sections of the local `REQUIREMENTS.md` and `IMPLEMENTATION_PROMPT.md`. Keep product and setup guidance in `README.md`.
- Write repository content in English. Preserve English and Polish UI localization.
- Keep both local documents, secrets, device IDs, Tailscale addresses and hostnames, home paths, and raw diagnostics out of Git.
- While the repo is private, verify locally. Keep GitHub Actions disabled. No workflows, hosted CI/CD, or remote builds.
- Preserve sign-in, OS security, and open apps. Ask before signing out, rebooting, or changing services.
- Keep project checks in `scripts/proofly/`. Report gaps and get explicit owner approval for each change to Proofly itself, including plugins and experiments.

<!-- proofly:begin -->

## Verification

- Follow [proofly-verify](.agents/skills/proofly-verify/SKILL.md). Before feature or fix work, run `proofly goal show` and preserve existing criteria when setting the Change Goal.
- Use `proofly trial <id>` for targeted checks (`m4-verify`, `large-screen-verify`, `m5-verify`, `m6-verify`). See `proofly.config.json` for all checks.
- Finish with `proofly run` and `proofly goal verify`. Report failures, reasons for `UNVERIFIED`, and missing evidence. Never weaken checks or waive results.
- Use the matching Proofly skill for setup, requirements, or E2E migration.

<!-- proofly:end -->
