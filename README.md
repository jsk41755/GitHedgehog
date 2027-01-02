<div align="center">
  <img src="assets/icons/app-icon.png" width="112" height="112" alt="GitHedgehog Logo" />
  <h1>GitHedgehog</h1>
  <p>
    <strong>Ultra-lightweight, cross-platform native Git GUI desktop client built with Rust &amp; GPUI.</strong>
  </p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/License-Apache_2.0-2684FF.svg" alt="License: Apache 2.0" /></a>
    <img src="https://img.shields.io/badge/Rust-Edition_2024-orange.svg" alt="Rust Edition 2024" />
    <img src="https://img.shields.io/badge/UI-GPUI_GPU_Native-38BDF8.svg" alt="GPUI Native" />
    <img src="https://img.shields.io/badge/Platform-Windows%20%7C%20Ubuntu%20%7C%20macOS-172B4D.svg" alt="Platforms" />
  </p>
  <p>
    <strong>English</strong> · <a href="README.ko.md">한국어</a>
  </p>
</div>

<br />

<div align="center">
  <img src="assets/screenshots/history-light.png" alt="GitHedgehog Commit Graph and Live Diff Preview (Classic Light Theme)" width="100%" />
</div>

---

## Overview

**GitHedgehog** is an ultra-lightweight, cross-platform native Git desktop client engineered from the ground up in **pure Rust** using the GPU-accelerated **GPUI** framework. It pairs an intuitive, information-dense classic desktop Git layout with complete power-user workflows (commit graph, interactive staging, 3-way merge editor, visual interactive rebase, Git Flow, worktrees, and integrated terminal) — with zero Electron overhead.

GitHedgehog renders with Direct3D 11 on Windows, Vulkan on Linux, and Metal on macOS. Memory use varies with the number of open repositories and the size of their changes.

### Highlights

- **Native GPU Performance & Low Memory**: Virtualized commit graph (`uniform_list`), debounced filesystem watcher, and bounded buffers (50-step Undo/Redo, 2,000-line PTY ring buffer).
- **Intuitive Classic Desktop Layout**: Big-icon action toolbar, structured left sidebar (`WORKSPACE`, `BRANCHES`, `TAGS`, `REMOTES`, `STASHES`, `WORKTREES`, `SUBMODULES`, `LFS & HOOKS`), and split commit/diff previews.
- **One-Click Light / Dark Themes & Bilingual UI**: Instant switching between **Classic Light** and **Dark** themes, plus built-in **English / 한국어** language switching in Settings (auto-detects OS locale on first run).
- **Native OS Drag & Drop**: Drop any Git repository folder directly onto the window to open it in a tab — or drop a regular folder for one-click `git init`.
- **100% Local-Only & Zero Telemetry**: Zero central server, cloud backend, or telemetry — all repositories, **Multi-Repo Workspaces**, and **Saved Patches** stay strictly on your device, and private Git remotes authenticate directly via SSH keys or your OS Git Credential Manager.

---

## Screenshots

### Dark Theme & Multi-Lane Commit Graph
<p>Straight-line swimlane DAG rendering with branch/tag badges, commit inspection, changed file statistics, and live inline/split diff preview.</p>
<img src="assets/screenshots/history-dark.png" alt="GitHedgehog Dark Theme Commit Graph" width="100%" />

### File Status, Interactive Hunk & Line Staging
<p>Stage individual lines, stage or discard hunks, switch between Inline Diff, Split Diff, built-in File Editor, and Git Blame, and commit with Amend or GPG/SSH signing.</p>
<img src="assets/screenshots/file-status.png" alt="GitHedgehog File Status and Interactive Staging" width="100%" />

### Drag & Drop Project Welcome Screen
<p>Drag and drop any local project folder onto GitHedgehog to open existing Git repositories immediately or initialize new ones in one click.</p>
<img src="assets/screenshots/welcome-dropzone.png" alt="GitHedgehog Welcome Screen and Drag-and-Drop" width="100%" />

### Settings & Language Switcher
<p>Configure repository author identity, switch between English and Korean instantaneously, and toggle Light / Dark themes cleanly.</p>
<img src="assets/screenshots/settings.png" alt="GitHedgehog Settings and Language Switcher" width="100%" />

---

## Feature Matrix

| Category | Capabilities |
| :--- | :--- |
| **Visual Commit Graph** | GPU-rendered multi-lane DAG, branch/tag pills, commit search (message, SHA, author), commit details, changed file list, live Inline & Split diff |
| **Staging & Editing** | Staged/Unstaged file status, Hunk and line staging, hunk discard, built-in text editor, Git Blame view, Amend, GPG/SSH commit signing |
| **Branching & History** | Branch create/checkout/merge/delete, Tags, Stash push/pop/apply/drop, **3-Way Merge Conflict Editor**, **Interactive Rebase GUI** (`pick`/`reword`/`squash`/`fixup`/`edit`/`drop`), 50-step Undo/Redo |
| **Advanced Git** | **Git Flow** (`init`, `feature`, `release`, `hotfix`), **Worktrees** (add/remove/terminal), **Submodules**, **Git LFS** & **Git Hooks** inspection |
| **Integrated Terminal** | Cross-platform `portable-pty` worktree-aware multi-session dockable terminal with bounded 2,000-line scrollback |
| **Productivity & Local Data** | **Multi-Repo Workspaces**, **Saved Patches** (100% on-device storage with cross-process locking), Command Palette, native SSH / Git Credential Manager support |
| **Usability** | Native Drag & Drop repo opening, Classic Light & Dark themes, **English / 한국어** instant language toggle |

---

## Repository settings and recovery

- **Settings** lets you set the author name and email for future commits in the current repository. Existing commits and global Git settings stay unchanged.
- **REMOTES** lets you add or remove a remote. Removing a remote clears local tracking refs and associated settings. Use Push to choose the destination remote and branch.
- **History search** accepts a literal message fragment, a commit ID of at least seven characters, or `author:Alex`. Queries run 300 ms after typing stops.
- **Previews and the editor** reject inputs above 16 MiB or 250,000 lines. Blame output includes Git metadata. Diff and blame previews display up to 8 KiB per line at a UTF-8 boundary. Staging still uses the complete line. Use the terminal for larger changes.
- **Discarded untracked files** can be restored with Undo while the tab is open. Move any new file at the same path aside first. If you closed the tab or the filesystem lacks hard link support, run `git rev-parse --absolute-git-dir` in the repository and copy the file from `hedgehog-trash/<operation ID>/<original path>` under that directory. These files do not expire automatically. Hard reset and discarded changes to tracked files are outside this recovery mechanism.

## Upgrading from v0.1.0 (Self-Hosted Backend Removal)

Starting with **v0.2.0**, GitHedgehog is **100% local-only** — the optional self-hosted sync backend and GitHub OAuth login have been removed to eliminate server maintenance, credential storage surface, and telemetry risk:

- **Existing on-device data is preserved automatically**: Local workspaces (`offline_db.json`), saved patch sidecars (`offline_patches/`), and UI preferences continue working without any migration step. Default data locations:
  - **Windows**: `%LOCALAPPDATA%\githedgehog\GitHedgehog\data\`
  - **macOS**: `~/Library/Application Support/io.githedgehog.GitHedgehog/`
  - **Linux**: `~/.local/share/githedgehog/` (or `$XDG_DATA_HOME/githedgehog/`)
- **Recovering legacy `local_db.json` & unsynced account rows**: Earlier builds stored both local and account-scoped records in `local_db.json`. GitHedgehog automatically imports local rows (`local-hedgehog-user`) into `offline_db.json` while leaving `local_db.json` untouched on disk as a read-only backup. If you had unsynced workspaces or patches under a previous account UUID, inspect `local_db.json` (and `offline_patches/`) to recover their JSON metadata and diff contents.
- **If you ran an optional self-hosted database**: Export your `workspaces` and `cloud_patches` rows from PostgreSQL before upgrading (or remain on `v0.1.0` if you require external sync).
- **Optional keyring cleanup**: Any OAuth tokens previously stored under the `io.githedgehog.desktop` service entry in Windows Credential Manager, macOS Keychain, or Linux Secret Service are no longer accessed and can be safely removed.
- **Private Git remotes**: Continue working seamlessly via native SSH keys or your OS Git Credential Manager (`git config --global credential.helper`).

---

## Installation

Pre-built binaries are published automatically on the **GitHub Releases** page for every tagged version (`v*`).

We recommend Git 2.34 or newer. Install Git and run `git --version` to check that it is on your `PATH`. The Ubuntu `.deb` package installs Git automatically.

### Windows (10 / 11, `x86_64`)
1. Download and run `GitHedgehog-vX.Y.Z-windows-x86_64-setup.exe` from Releases.
2. Installs `git-hedgehog.exe`, `LICENSE`, `NOTICE`, `PRIVACY.md`, `THIRD-PARTY-LICENSES.txt`, and `README.md`, and registers GitHedgehog in **Windows Settings → Apps → Installed Apps** and the Start Menu (no Administrator rights or separate Visual C++ Redistributable required).
3. For unsigned builds before Authenticode code signing is configured: if Windows Defender SmartScreen shows *"Windows protected your PC"*, verify the SHA-256 checksum and build provenance below, then click **More info → Run anyway**.

### Linux (Ubuntu 22.04 LTS & 24.04 LTS, `x86_64`)
**Option A — Debian Package (`.deb`, Recommended):**
```bash
sudo apt install ./git-hedgehog_X.Y.Z_ubuntu-24.04_amd64.deb
# Or for Ubuntu 22.04 LTS:
# sudo apt install ./git-hedgehog_X.Y.Z_ubuntu-22.04_amd64.deb
```

**Option B — Portable Tarball (`.tar.gz`):**
```bash
tar -xzf GitHedgehog-vX.Y.Z-ubuntu-24.04-x86_64.tar.gz
./git-hedgehog-vX.Y.Z-ubuntu-24.04-x86_64/bin/git-hedgehog
```

### macOS (Apple Silicon `arm64` & Intel `x86_64`)
1. Download `GitHedgehog-vX.Y.Z-macos-arm64.zip` (Apple Silicon) or `GitHedgehog-vX.Y.Z-macos-x86_64.zip` (Intel).
2. Unzip and drag `GitHedgehog.app` into `/Applications`.
3. For ad-hoc signed builds before Apple Notarization is configured: open `GitHedgehog.app` once, click **Done**, then open **System Settings → Privacy & Security → Open Anyway** — or clear the quarantine attribute in Terminal:
   ```bash
   xattr -dr com.apple.quarantine /Applications/GitHedgehog.app
   ```

### Verifying Downloads
Every release includes `SHA256SUMS.txt` and cryptographic **GitHub Build Provenance Attestations**:
```bash
# Linux (SHA-256)
sha256sum -c SHA256SUMS.txt --ignore-missing

# macOS (SHA-256)
shasum -a 256 -c SHA256SUMS.txt --ignore-missing

# Windows PowerShell (SHA-256 — compare against SHA256SUMS.txt)
Get-FileHash .\GitHedgehog-vX.Y.Z-windows-x86_64-setup.exe -Algorithm SHA256

# Verify GitHub Actions build provenance via GitHub CLI (all platforms)
gh attestation verify <downloaded-archive> --repo jsk41755/GitHedgehog
```

See [CHANGELOG.md](CHANGELOG.md) for release history and [PRIVACY.md](PRIVACY.md) for local data and diagnostic log locations (`git-hedgehog.log`).

---

## Building from Source

### Prerequisites
- **Rust** (stable toolchain, Edition 2024)
- **Git** CLI

### Windows
```powershell
cargo build --locked --release --bin git-hedgehog
.\target\release\git-hedgehog.exe
```

### Ubuntu 22.04 LTS / 24.04 LTS
```bash
sudo apt-get update && sudo apt-get install -y \
  build-essential pkg-config clang \
  libx11-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
  libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
  libfontconfig1-dev libfreetype6-dev libvulkan-dev

cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

### macOS
```bash
xcode-select --install
cargo build --locked --release --bin git-hedgehog
./target/release/git-hedgehog
```

### Running Tests
```bash
cargo test --locked --workspace
```

---

## Workspace Architecture

```text
git-hedgehog/
├── crates/
│   ├── hedgehog-core/      # Native git engine, DAG swimlane layout, diff/hunk parser, 3-way merge, rebase, GitFlow, undo/redo, watcher
│   ├── hedgehog-auth/      # Pure on-device local store (LocalStore) for Multi-Repo Workspaces and Saved Patches
│   ├── hedgehog-terminal/  # Cross-platform portable-pty multi-session terminal with bounded ring buffer
│   └── hedgehog-app/       # GPUI desktop UI, themes, i18n (EN/KO), commit graph, diff/merge/rebase views, drag & drop
├── assets/
│   ├── icons/              # Flat Hedgehog PNG/ICO app icons
│   ├── packaging/          # Windows Inno Setup (.iss), Linux .desktop entry & macOS Info.plist
│   └── screenshots/        # Documentation screenshots
├── scripts/
│   ├── generate-third-party-licenses.py  # Generates THIRD-PARTY-LICENSES.txt from Cargo metadata for releases
│   └── prepare-release-readme.py         # Rewrites non-bundled README relative links to tag-pinned GitHub URLs
└── .github/workflows/
    ├── ci.yml              # Cross-platform CI tests, formatting & Clippy checks (push/PR)
    ├── pr-checks.yml       # PR commit signature verification & Conventional Commits title checks
    └── release.yml         # Automated multi-OS build, signing, provenance attestation & GitHub Release on v* tags
```

---

## Automated Releases & Code Signing (GitHub Actions)

GitHedgehog ships with a complete tag-driven release pipeline in [`.github/workflows/release.yml`](.github/workflows/release.yml).

Update the workspace version in `Cargo.toml`, run `cargo check --workspace` to refresh `Cargo.lock`, and commit both files. Push a matching tag such as `v0.2.0` to publish. The workflow rejects mismatched versions.
```bash
git tag -a v0.2.0 -m "Release v0.2.0"
git push origin v0.2.0
```

GitHub Actions automatically:
1. Runs the full workspace test suite using `Cargo.lock`.
2. Builds and packages release artifacts for **Windows (`x86_64` statically-linked CRT Inno Setup installer)**, **Ubuntu 22.04 & 24.04 LTS (`.deb` + `.tar.gz`)**, and **macOS (`arm64` + `x86_64` `.app.zip`)**.
3. Verifies every installer/archive, tests `.deb` install & uninstall in clean Ubuntu containers, checks PE CRT imports on Windows, and executes `--version` & `--self-check` natively on Windows, Linux, macOS Intel, and macOS Apple Silicon (`arm64`).
4. Attaches cryptographic **GitHub Artifact Build Provenance Attestations** to every release binary.
5. Generates `SHA256SUMS.txt` and publishes a **GitHub Release** with auto-generated release notes (any tag containing `-`, such as `v0.2.0-beta.1` or `v0.2.0-rc.1`, is automatically marked as a Pre-release).

### Optional Code Signing Secrets
The release workflow automatically activates full OS code signing and notarization whenever the following repository Secrets are configured (otherwise falling back cleanly without failing):

| Platform | GitHub Actions Secrets | Behavior When Configured |
| :--- | :--- | :--- |
| **All OSes (Default)** | *(None — automatic)* | Free GitHub Build Provenance Attestation (`actions/attest-build-provenance`) + `SHA256SUMS.txt` |
| **Windows** | `WINDOWS_CERT_PFX_BASE64`, `WINDOWS_CERT_PASSWORD` | Authenticode SHA-256 signing via `signtool.exe` with RFC-3161 TSA fallback (DigiCert / Sectigo / GlobalSign) |
| **macOS** | `MACOS_CERT_P12_BASE64`, `MACOS_CERT_PASSWORD`, `MACOS_SIGNING_IDENTITY`, `APPLE_ID`, `APPLE_TEAM_ID`, `APPLE_APP_SPECIFIC_PASSWORD` | Developer ID hardened-runtime `codesign` + Apple `notarytool` notarization & stapling |
| **Linux & Checksums** | `RELEASE_GPG_PRIVATE_KEY`, `RELEASE_GPG_PASSPHRASE` *(optional)* | GPG detached `.asc` signatures for `SHA256SUMS.txt` and all Linux `.deb` / `.tar.gz` packages |

---

## Community & Governance

- **Contributing**: See [CONTRIBUTING.md](CONTRIBUTING.md) for local setup, architecture guidelines, and PR checklists.
- **Code of Conduct**: Participation is governed by the [Contributor Covenant Code of Conduct](CODE_OF_CONDUCT.md).
- **Accessibility**: See [ACCESSIBILITY.md](ACCESSIBILITY.md) for current WCAG contrast/usability support and our GPUI assistive-technology roadmap.
- **Security**: Report vulnerabilities privately per [SECURITY.md](SECURITY.md).
- **Privacy**: Official builds run locally with zero telemetry; see [PRIVACY.md](PRIVACY.md).

---

## License & Trademarks

Copyright 2026 GitHedgehog Contributors.

Licensed under the **Apache License, Version 2.0** (the "License"); you may not use this project except in compliance with the License. See [LICENSE](LICENSE) and [NOTICE](NOTICE) for full details and third-party attributions.

*Git is a trademark of Software Freedom Conservancy. GitHub is a trademark of GitHub, Inc. GitHedgehog is an independent open-source project not affiliated with either organization.*
