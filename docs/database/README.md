# Optional Self-Hosted Sync (Saved Patches & Workspaces)

Official GitHedgehog builds run 100% locally with no central server. This directory is only needed if you choose to deploy your own self-hosted PostgreSQL/Auth sync backend using `SUPABASE_URL` and `SUPABASE_ANON_KEY`.

Saved Patches synced to a self-hosted backend are private to the GitHub account that created them. The legacy `share_code` is a label and grants no access.

## Before releasing a client

1. Confirm the intended cloud sync database runs PostgreSQL 15 or newer. The patch view uses `security_invoker` to enforce the caller's row policies.
2. For a new project, run [schema.sql](schema.sql) in that project's SQL editor. For an existing GitHub-backed project with `public.is_github_oauth_user()`, run section 3 from `begin;` through `commit;` together. It updates the read policy for existing and future patches without deleting rows. Check for additional custom SELECT or ALL policies that may also grant access.
3. In staging, save a harmless patch as account A and sign in as account B. Confirm B cannot see or apply A's patch. Verify A can still view the patch after restarting. Test through authenticated sessions because administrative access can bypass row policies.

New clients use `private_cloud_patches` for both reads and writes. If the migration is missing, the client cannot sync patches. Updating a desktop binary alone does not change the server policy. If the previous policy was deployed, review historical exposure of source changes and author emails.

## Local storage

Offline mode stores data under the OS user's app data directory in `offline_db.json`. On first offline save it copies only offline-owned records from the older `local_db.json`. Signed-in sessions no longer cache patch bodies or workspace paths in these files. The old file is retained for recovery and can contain private or unsynced drafts. Review those drafts and retire the old file according to your retention policy once recovery is complete.
