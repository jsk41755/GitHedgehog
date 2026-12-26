# Security Policy

## Supported Versions

| Version | Supported |
| :--- | :--- |
| `0.1.x` (latest `main`) | Yes |

## Security Architecture Highlights

- **OS Native Keyring**: All GitHub OAuth tokens and refresh tokens are stored exclusively in your operating system's credential manager (Windows Credential Manager, macOS Keychain, or Linux Secret Service) — never written to `.git/config` or plaintext files.
- **PKCE S256 OAuth Flow**: GitHub authentication uses OAuth 2.0 with PKCE (`S256`) over a localhost loopback callback.
- **Ephemeral Git Credentials**: Private repository operations pass credentials via ephemeral `GIT_ASKPASS` helpers scoped to individual Git invocations.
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
