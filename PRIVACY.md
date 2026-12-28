# Privacy Policy

GitHedgehog is a local-first open-source desktop Git client maintained by independent contributors.

## Official Builds (Default Local-Only Mode)

Official GitHedgehog builds ship **without any central backend, analytics, crash reporting, or telemetry**:

- **No maintainer-operated servers**: Official builds do not send your repositories, commit data, credentials, saved patches, workspaces, email address, or usage telemetry to any server operated by the GitHedgehog maintainers.
- **On-device storage only**:
  - Multi-repo workspaces and saved patches are stored locally under your OS user application data directory (`offline_db.json` and `offline_patches/`).
  - UI preferences (language and theme) are stored locally in your user configuration directory.
  - Any Git credentials for remote operations are handled by your local Git installation (SSH keys or your system Git Credential Manager).
- **Direct remote connections**: When you run Git network operations (Clone, Fetch, Pull, Push), Git connects directly to the remote Git host(s) you configure.

## Optional Self-Hosted Sync

If you or your organization voluntarily build or run GitHedgehog with custom `SUPABASE_URL` and `SUPABASE_ANON_KEY` environment variables pointing to your own self-hosted backend (using [`docs/database/schema.sql`](docs/database/schema.sql)):

- Data synced through that backend (such as GitHub OAuth account metadata, workspaces, and private saved patches) is sent exclusively to **your configured self-hosted endpoint**.
- OAuth tokens issued for that self-hosted session are stored locally in your operating system's native credential manager (Windows Credential Manager, macOS Keychain, or Linux Secret Service).
- The operator of that self-hosted backend — not the GitHedgehog project maintainers — acts as the data controller responsible for privacy compliance, data retention, and deletion requests.
