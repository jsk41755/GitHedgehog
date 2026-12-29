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
