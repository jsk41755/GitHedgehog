# Security Policy

## Supported Versions

| Version | Supported |
| :--- | :--- |
| `0.2.x` (latest `main`) | Yes |

## Security Architecture Highlights

- **Zero External Backend & Zero Telemetry**: GitHedgehog operates 100% locally with no bundled cloud backend, OAuth endpoints, or telemetry collectors.
- **Native Git Credential Handling**: Private repository authentication is delegated strictly to your local Git installation (SSH keys or your OS Git Credential Manager) — GitHedgehog never stores remote credentials in plaintext or `.git/config`.
- **Hardened Local Storage & Git Subprocess Safety**: Local workspaces and saved patches use cross-process file locking, atomic file writes, and case-safe sidecar naming; Git subprocess invocations scrub inherited `GIT_DIR` / `GIT_WORK_TREE` variables and guard against overwriting untracked/ignored local files.
- **Supply-Chain Provenance**: Official GitHub Releases include `SHA256SUMS.txt` and GitHub Artifact Build Provenance Attestations.

## Reporting a Vulnerability

Please **do not** report security vulnerabilities through public GitHub issues.

Instead, report vulnerabilities privately via **GitHub Security Advisories**:
https://github.com/jsk41755/GitHedgehog/security/advisories/new

Please include:
- A clear description of the vulnerability and potential impact
- Steps to reproduce or a minimal proof of concept
- Affected OS and GitHedgehog version

We will acknowledge receipt promptly and coordinate a fix and disclosure timeline with you.
