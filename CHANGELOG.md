# Changelog

All notable changes to **GitHedgehog** are documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.2.0] — Unreleased

### Breaking Changes
- **100% Local-Only Architecture**: Removed the optional self-hosted backend sync integration, OAuth sign-in flow, and unused `githedgehog://` custom URL protocol handler.
  - Existing local workspaces (`offline_db.json`), saved patch sidecars (`offline_patches/`), and UI preferences (`preferences.json`) are preserved automatically.
  - Any legacy `local_db.json` file is imported safely for local records and kept untouched as a read-only backup.
  - Previously stored OS keyring entries under `io.githedgehog.desktop` are no longer read and may be safely removed.
  - Private Git remotes continue authenticating natively via SSH keys or your OS Git Credential Manager.

### Added
- **Unified Git Execution & Transaction Primitives (`hedgehog-core`)**: Centralized env scrubbing (`GIT_DIR`, `GIT_INDEX_FILE`, `GIT_CONFIG`, editor/diff overrides), automatic UTF-8 encoding isolation, fail-closed exit-code classification, `HeadSnapshot`, kernel advisory locks, two-phase atomic commits with rollback, OS-locked CAS saves, and `GitConfigTxn` transactional local config writes.
- **Persistent Diagnostics & Startup Error Reporting**: Bounded on-device `git-hedgehog.log` with panic hook and native OS startup error dialogs if window/GPU initialization fails.
- **macOS Finder/Dock Integration**: Enriches `PATH` with Homebrew locations (`/opt/homebrew/bin`, `/usr/local/bin`), probes Homebrew Git directly, and starts embedded zsh/bash shells as login shells (`-l`).
- **Confirmation & Safety Guards**: Added confirmation prompts before discarding unsaved edits via Editor/Conflict `Reload`, ignored-file overwrite protection for `reset --hard` and `merge`/`cherry-pick`/`revert --abort`, and stale-hunk verification across all partial staging/discarding operations.
- **Native Packaging Hardening**: Static VC++ CRT Windows installer with TSA fallback signing & Authenticode verification, Ubuntu 22.04/24.04 `.deb` with EGL/GLES fallback recommendations, macOS Apple Silicon + Intel verification, and cross-platform SHA-256 + GitHub Build Provenance verification docs.

### Fixed
- Prevented Unix PID-reuse `SIGKILL` hazards when dropping already-exited embedded terminal sessions.
- Fixed commit signing settings staying overridden by stale in-memory `sign_commit` state and valueless `[commit]\n\tgpgsign` config entries.
- Fixed async conflict resolution saves wiping a different open conflict file's unsaved draft, `Ctrl/Cmd+K` overwriting open modals or bypassing loading overlays, and ghost drafts blocking tab/window close after hard reset or rebase abort/skip.
- Fixed untracked file partial hunk/line staging, `" b/"` filename diff parsing, `EXDEV` cross-device untracked discard in linked worktrees, Linux `.git/reftable/` auto-refresh watching, and mixed-case legacy saved patch upserts.

## [0.1.0] — Initial Release
- Initial cross-platform native Rust + GPUI desktop Git client for Windows, macOS, and Linux.
- GPU-accelerated commit graph, virtualized sidebar & diff viewer, interactive rebase planner, 3-way merge conflict editor, GitFlow workflows, worktree-aware embedded terminal, and English/Korean localization.
