## Summary

<!-- Describe what this PR changes and why. -->

## Type of Change

- [ ] Bug fix
- [ ] New feature
- [ ] Refactor / Performance improvement
- [ ] Documentation / Accessibility / Localization
- [ ] CI / Release automation

## Checklist

- [ ] All commits in this PR are signed (GPG / SSH / Verified Bot)
- [ ] `cargo fmt --all -- --check` and `cargo clippy --workspace --all-targets -- -D warnings` pass with zero warnings
- [ ] `cargo test -p hedgehog-core -p hedgehog-auth -p hedgehog-terminal` passes locally
- [ ] `cargo check --workspace` passes with zero warnings
- [ ] User-facing UI text includes both English and Korean via `app.language.t(...)`
- [ ] Screenshots attached (if UI changed)
- [ ] I agree to contribute this work under the Apache License 2.0
