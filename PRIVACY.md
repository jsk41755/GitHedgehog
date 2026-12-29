# Privacy Policy

GitHedgehog is a 100% local-only open-source desktop Git client maintained by independent contributors.

## Local-Only Architecture & Zero Telemetry

GitHedgehog ships **without any central backend, cloud sync service, analytics, crash reporting, or telemetry**:

- **No maintainer-operated servers**: GitHedgehog never sends your repositories, commit data, credentials, saved patches, workspaces, email address, or usage telemetry to any server operated by the GitHedgehog maintainers or any third-party cloud service.
- **On-device storage only**:
  - Multi-repo workspaces and saved patches are stored strictly on your device under your OS user application data directory (`offline_db.json` and `offline_patches/`).
  - UI preferences (language, theme, and open repository tabs) are stored locally in your user configuration directory.
  - Any Git credentials for private remote operations are handled exclusively by your local Git installation (SSH keys or your system Git Credential Manager).
- **Direct remote connections**: When you run Git network operations (Clone, Fetch, Pull, Push), your local `git` binary connects directly to the remote Git host(s) you configure.

## Upgrading from v0.1.0 (Removal of Optional Self-Hosted Sync)

Starting with **v0.2.0**, the optional self-hosted sync backend and GitHub OAuth login have been completely removed:

- **Local data preserved**: Existing on-device workspaces (`offline_db.json`), saved patches (`offline_patches/`), and UI preferences continue working automatically.
- **Self-hosted server data**: If you previously configured a custom self-hosted database, export your `workspaces` and `cloud_patches` tables from your server before upgrading (or remain on `v0.1.0` if you require external sync).
- **Old OS keyring entries**: Any OAuth tokens previously stored under the `git-hedgehog` service entry in Windows Credential Manager, macOS Keychain, or Linux Secret Service are no longer read and may be safely deleted.
