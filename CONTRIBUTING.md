# Contributing to GitHedgehog

Thank you for your interest in contributing to **GitHedgehog**! We welcome bug reports, feature suggestions, translations, documentation improvements, accessibility enhancements, and pull requests.

By contributing to this repository, you agree to abide by our [Code of Conduct](CODE_OF_CONDUCT.md) and license your contributions under the [Apache License 2.0](LICENSE) (Section 5).

---

## Development Setup

### Prerequisites
- **Rust** stable toolchain (Edition 2024)
- **Git** CLI available on `PATH`
- **CMake** (required for TLS `aws-lc-sys` builds)
- **Linux (Ubuntu 22.04 / 24.04 LTS)** native libraries:
  ```bash
  sudo apt-get update && sudo apt-get install -y \
    build-essential cmake pkg-config clang \
    libx11-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev \
    libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev \
    libfontconfig1-dev libfreetype6-dev libvulkan-dev libasound2-dev \
    libsecret-1-dev libdbus-1-dev
  ```
- **macOS**: Xcode Command Line Tools (`xcode-select --install`)

### Building & Testing Locally
```bash
# Run unit & integration tests
cargo test -p hedgehog-core -p hedgehog-auth -p hedgehog-terminal

# Check full workspace compilation
cargo check --workspace

# Run the desktop application
cargo run --bin git-hedgehog
```

---

## Architecture Guidelines

- **`crates/hedgehog-core`**: Pure Git CLI orchestration, DAG layout, diff/hunk patch builder, 3-way merge parser, rebase planner, Git Flow, undo/redo, and file watcher. Keep this crate UI-agnostic and well unit-tested.
- **`crates/hedgehog-auth`**: Unified GitHub OAuth 2.0 PKCE flow, OS Keyring storage (chunked UTF-8 secrets for Windows 2,560-byte compatibility), GitHub REST API, and cloud sync.
- **`crates/hedgehog-terminal`**: Cross-platform `portable-pty` terminal sessions with bounded scrollback buffers.
- **`crates/hedgehog-app`**: GPUI desktop UI, themes (`theme.rs`), bilingual i18n (`i18n.rs`), and interactive views.

### Key UI & Stability Rules
1. **No blocking OS dialogs on the GPUI UI thread**: Always use GPUI's asynchronous `cx.prompt_for_paths(...)` rather than synchronous native dialogs to avoid re-entrant `AppCell` borrow panics.
2. **Modal hit-test occlusion**: All modal overlays must set `.occlude()` and stop mouse propagation so clicks never bleed through to elements behind the overlay.
3. **TitleBar non-interactivity**: Keep interactive controls outside `TitleBar` (in client `HTCLIENT` space) so Windows `WM_NCHITTEST` never swallows single left-clicks.
4. **Bilingual UI (`i18n`)**: Add both English and Korean strings via `app.language.t("English", "한국어")` for all user-facing labels.
5. **Memory discipline**: Keep lists virtualized (`uniform_list`) and background history/terminal buffers strictly bounded.

---

### Local Git Hooks (Pre-Commit Lint & Commit Message Validation)
Activate the repository's shared Git hooks once after cloning so formatting (`rustfmt`), `clippy -D warnings`, secret guards, and Conventional Commits checks run automatically on every commit:

```bash
git config core.hooksPath .githooks
```

### Signed Commits Requirement (GPG / SSH / Verified Bot)
All commits submitted via Pull Request **must be cryptographically signed** and show as **Verified** on GitHub (GPG, SSH, S/MIME, or GitHub-verified bots such as Dependabot):

```bash
# Option A: Sign with GPG
git config --global user.signingkey <YOUR_GPG_KEY_ID>
git config --global commit.gpgsign true

# Option B: Sign with your existing SSH key (Git 2.34+)
git config --global gpg.format ssh
git config --global user.signingkey ~/.ssh/id_ed25519.pub
git config --global commit.gpgsign true
```

## Pull Request Process

1. Fork the repository and create a descriptive branch from `main` (e.g., `feat/keyboard-nav` or `fix/diff-scroll`).
2. Activate `.githooks` (`git config core.hooksPath .githooks`) and ensure all commits are **GPG/SSH signed**.
3. Follow [Conventional Commits](https://www.conventionalcommits.org/) for both commit messages and the PR title (`feat:`, `fix:`, `docs:`, `refactor:`, `test:`, `ci:`).
4. Ensure formatting, lints, compilation, and tests pass cleanly:
   ```bash
   cargo fmt --all -- --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test -p hedgehog-core -p hedgehog-auth -p hedgehog-terminal
   cargo check --workspace
   ```
5. Open a Pull Request describing the motivation, changes, and screenshots (for UI changes).

---

## Reporting Issues

- **Bugs**: Use the [Bug Report](.github/ISSUE_TEMPLATE/bug_report.yml) template and include your OS version, Git version, and reproduction steps.
- **Feature Requests & Accessibility Barriers**: Use the [Feature Request](.github/ISSUE_TEMPLATE/feature_request.yml) template.
- **Security Vulnerabilities**: Do **not** open a public issue; follow [SECURITY.md](SECURITY.md).
