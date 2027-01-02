# Privacy Policy

GitHedgehog is a 100% local-only open-source desktop Git client maintained by independent contributors.

## Local-Only Architecture & Zero Telemetry

GitHedgehog ships **without any central backend, cloud sync service, analytics, crash reporting, or telemetry**:

- **No maintainer-operated servers**: GitHedgehog never sends your repositories, commit data, credentials, saved patches, workspaces, email address, or usage telemetry to any server operated by the GitHedgehog maintainers or any third-party cloud service.
- **On-device storage only**:
  - Multi-repo workspaces, saved patches, UI preferences (language, theme, and open repository tabs), and a bounded local diagnostic log (`git-hedgehog.log`) are stored strictly on your device under your OS user application data directory (`offline_db.json`, `offline_patches/`, `preferences.json`, and `git-hedgehog.log`).
  - Any Git credentials for private remote operations are handled exclusively by your local Git installation (SSH keys or your system Git Credential Manager).
- **Direct remote connections**: When you run Git network operations (Clone, Fetch, Pull, Push), your local `git` binary connects directly to the remote Git host(s) you configure.

## Upgrading from v0.1.0 (Removal of Optional Self-Hosted Sync)

Starting with **v0.2.0**, the optional self-hosted sync backend and GitHub OAuth login have been completely removed:

- **Local data preserved**: Existing on-device workspaces (`offline_db.json`), saved patch sidecars (`offline_patches/`), and UI preferences continue working automatically. Default app data directories:
  - **Windows**: `%LOCALAPPDATA%\githedgehog\GitHedgehog\data\`
  - **macOS**: `~/Library/Application Support/io.githedgehog.GitHedgehog/`
  - **Linux**: `~/.local/share/githedgehog/` (or `$XDG_DATA_HOME/githedgehog/`)
- **Legacy `local_db.json` backup & unsynced account rows**: Earlier builds stored mixed local and account-scoped records in `local_db.json`. On upgrade, local rows (`local-hedgehog-user`) are imported into `offline_db.json` while `local_db.json` is left untouched as a read-only backup. If you had unsynced workspaces or patches stored under a previous account UUID in `local_db.json`, open `local_db.json` in a text editor before removing it and copy or re-save those entries (their diff text is inline in `patch_content` or inside `offline_patches/`).
- **Self-hosted server data**: If you previously configured a custom self-hosted database, export your `workspaces` and `cloud_patches` tables from your PostgreSQL server before upgrading (or remain on `v0.1.0` if you require external sync).
- **Old OS keyring entries**: Any OAuth tokens previously stored under the `io.githedgehog.desktop` service entry in Windows Credential Manager, macOS Keychain, or Linux Secret Service are no longer read and may be safely deleted.
