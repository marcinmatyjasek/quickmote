## Summary

<!-- Briefly describe what changed and why. -->

## Verification

<!-- List the commands and manual checks you ran locally. -->

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --release --workspace --locked -- --test-threads=1`
- [ ] `./scripts/verify-macos.sh` (on Apple silicon when changing macOS, Swift, or shared Rust code; add `--dmg` to also verify the disk image)

## Checklist

<!-- The default version bump is patch. Apply minor or major for a larger change. For forks, follow the versioning instructions in README.md. -->

- [ ] Repository content is in English; if UI strings changed, both English and Polish translations are updated.
- [ ] No secrets, Tailscale addresses/hostnames, device IDs, local home paths, or raw diagnostics are included.
