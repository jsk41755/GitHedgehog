//! Unified pre-mutation snapshot, exclusive locking, CAS write, and rollback primitives.
//!
//! Centralizes the state-safety invariants that were previously reimplemented ad-hoc across
//! `git_exec`, `rebase`, `merge`, `undo`, and `gitflow`:
//! - [`HeadSnapshot`]: fail-closed branch + HEAD OID snapshot and pre-execution verification.
//! - [`FileLock`] & [`TwoPhaseFileCommit`]: exclusive `.lock` file acquisition, Windows retry
//!   rename, and atomic two-file commit with automatic rollback under lock.
//! - [`write_text_file_cas`]: OS-locked compare-and-swap text writer (zero TOCTOU between read
//!   verification and write, shared by working-file saves and 3-way conflict saves).
//! - [`GitConfigTxn`]: transactional multi-key local Git config writer that rolls back earlier
//!   writes in reverse order if a later key fails or the transaction is dropped uncommitted.

use crate::error::{HedgehogError, Result};
use crate::git_cmd::GitExecProfile;
use crate::git_exec::{GitEngine, read_preview};
use std::fs::{File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Fail-closed snapshot of `(current_branch_name, head_oid)` captured before opening a modal or
/// starting an async operation, then verified immediately before mutating repository state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeadSnapshot {
    pub branch: Option<String>,
    pub oid: Option<String>,
}

impl HeadSnapshot {
    /// Captures the live checked-out branch and `HEAD` OID, failing closed on real Git errors
    /// while treating an unborn repository as `oid: None`.
    pub fn capture(engine: &GitEngine) -> Result<Self> {
        let branch = engine.current_branch_name()?;
        let oid = engine.resolve_head_oid_checked()?;
        Ok(Self { branch, oid })
    }

    pub fn from_parts(branch: Option<String>, oid: Option<String>) -> Self {
        Self {
            branch,
            oid: oid.map(|s| s.trim().to_string()).filter(|s| !s.is_empty()),
        }
    }

    /// Re-reads live `(branch, oid)` and refuses with `error_msg` if either diverged.
    pub fn verify_unchanged(&self, engine: &GitEngine, error_msg: &str) -> Result<()> {
        let live = Self::capture(engine)?;
        if live != *self {
            return Err(HedgehogError::InvalidOperation(error_msg.to_string()));
        }
        Ok(())
    }
}

/// Atomically renames `from` over `to`, retrying briefly on Windows sharing violations when a
/// concurrent reader (e.g. `git stash list`) temporarily holds the destination open.
pub(crate) fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
    for attempt in 0..10 {
        match std::fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(e)
                if cfg!(target_os = "windows")
                    && (e.kind() == std::io::ErrorKind::PermissionDenied
                        || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33)))
                    && attempt + 1 < 10 =>
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    }
    std::fs::rename(from, to)
}

/// RAII exclusive `.lock` file handle (`O_CREAT | O_EXCL`) with automatic cleanup on drop unless
/// committed via [`Self::commit_over`].
pub(crate) struct FileLock {
    path: PathBuf,
    file: Option<File>,
    armed: bool,
}

impl FileLock {
    /// Acquires an exclusive lock file at `path` with bounded retry attempts.
    pub(crate) fn acquire(
        path: PathBuf,
        max_attempts: usize,
        retry_delay: Duration,
        busy_msg: &str,
    ) -> Result<Self> {
        for attempt in 0..max_attempts.max(1) {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        armed: true,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if attempt + 1 < max_attempts {
                        std::thread::sleep(retry_delay);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Err(HedgehogError::InvalidOperation(busy_msg.to_string()))
    }

    /// Acquires an exclusive advisory lock with a wall-clock deadline and optional stale-lock
    /// reclamation (for long-lived advisory locks like `hedgehog-stash.lock`).
    pub(crate) fn acquire_with_stale_timeout(
        path: PathBuf,
        timeout: Duration,
        stale_after: Duration,
        busy_msg: &str,
    ) -> Result<Self> {
        let deadline = Instant::now() + timeout;
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => {
                    return Ok(Self {
                        path,
                        file: Some(file),
                        armed: true,
                    });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    if let Ok(meta) = std::fs::metadata(&path)
                        && let Ok(modified) = meta.modified()
                        && modified.elapsed().unwrap_or_default() > stale_after
                    {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                    if Instant::now() >= deadline {
                        return Err(HedgehogError::InvalidOperation(busy_msg.to_string()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Writes `bytes` to the lockfile, calls `sync_all()`, and closes the OS file handle so it
    /// is immediately ready for atomic rename on Windows.
    pub(crate) fn write_and_close(&mut self, bytes: &[u8]) -> Result<()> {
        let mut file = self
            .file
            .take()
            .ok_or_else(|| HedgehogError::InvalidOperation("Lock file handle already closed".into()))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        Ok(())
    }

    /// Closes any open file handle and atomically renames this lockfile over `target`.
    /// On failure, the lockfile is removed automatically when `self` drops.
    pub(crate) fn commit_over(mut self, target: &Path) -> Result<()> {
        drop(self.file.take());
        rename_with_retry(&self.path, target)?;
        self.armed = false;
        Ok(())
    }

    /// Convenience helper: acquires `lock_path`, writes+syncs `bytes`, and atomically commits over
    /// `target_path`.
    pub(crate) fn write_atomic(
        lock_path: PathBuf,
        target_path: &Path,
        bytes: &[u8],
        max_attempts: usize,
        retry_delay: Duration,
        busy_msg: &str,
    ) -> Result<()> {
        let mut lock = Self::acquire(lock_path, max_attempts, retry_delay, busy_msg)?;
        lock.write_and_close(bytes)?;
        lock.commit_over(target_path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        drop(self.file.take());
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

/// Commits two lockfile-backed files (e.g. `logs/refs/stash` + `refs/stash`) while holding the
/// primary exclusive lock across the entire commit and rollback window:
/// 1. Writes & `sync_all()`s BOTH lockfiles BEFORE touching either destination.
/// 2. Renames secondary lockfile over `secondary_target`.
/// 3. Renames primary lockfile over `primary_target` via `rename_primary`.
/// 4. If step 3 fails, atomically restores `secondary_original_bytes` to `secondary_target` while
///    the primary lock is STILL exclusively held, then drops the primary lock and returns the error.
pub(crate) fn commit_two_phase_locked<F>(
    mut primary_lock: FileLock,
    primary_target: &Path,
    primary_new_bytes: &[u8],
    mut secondary_lock: FileLock,
    secondary_target: &Path,
    secondary_original_bytes: &[u8],
    secondary_new_bytes: &[u8],
    rename_primary: F,
) -> Result<()>
where
    F: FnOnce(&Path, &Path) -> std::io::Result<()>,
{
    let secondary_lock_path = secondary_lock.path().to_path_buf();
    // Phase 1: durably write & close BOTH lockfiles before modifying either live file.
    secondary_lock.write_and_close(secondary_new_bytes)?;
    primary_lock.write_and_close(primary_new_bytes)?;

    // Phase 2: commit secondary, then commit primary.
    secondary_lock.commit_over(secondary_target)?;
    if let Err(e) = rename_primary(primary_lock.path(), primary_target) {
        // Phase 3 (rollback): restore secondary's original bytes while `primary_lock` still holds
        // exclusive ownership over the pair.
        let _ = FileLock::write_atomic(
            secondary_lock_path,
            secondary_target,
            secondary_original_bytes,
            5,
            Duration::from_millis(10),
            "Could not acquire secondary lock during rollback",
        );
        drop(primary_lock);
        return Err(e.into());
    }
    primary_lock.armed = false;
    Ok(())
}

/// OS-locked Compare-And-Swap text file writer with zero TOCTOU window between verifying
/// `expected_original` and writing `new_content`:
/// - On Windows: opens exclusively (`share_mode(0)`) so external editors/processes cannot modify
///   the file while we verify and write.
/// - On Unix: holds an exclusive `flock` AND verifies `(dev, ino)` + non-symlink identity before
///   and after reading `expected_original`.
/// - Returns `Ok(true)` if the file matched `expected_original` and was written + synced,
///   `Ok(false)` if the file was modified externally, swapped, or became binary/non-UTF-8, and
///   `Err(...)` on read-only or I/O errors.
pub(crate) fn write_text_file_cas(target: &Path, expected_original: &str, new_content: &str) -> Result<bool> {
    if new_content.contains('\0') {
        return Err(HedgehogError::InvalidOperation(
            "Binary content cannot be saved".into(),
        ));
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let initial_meta = std::fs::symlink_metadata(target)?;
        if initial_meta.file_type().is_symlink() || !initial_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        if initial_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        let mut file = match OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(target)
        {
            Ok(f) => f,
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(32) | Some(33)) =>
            {
                return Ok(false);
            }
            Err(e) => return Err(e.into()),
        };
        if file.metadata()?.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        let bytes = match read_preview(&mut file) {
            Ok(b) => b,
            Err(_) => return Ok(false),
        };
        let Ok(existing) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        if existing.contains('\0') || existing != expected_original {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(0))?;
        file.write_all(new_content.as_bytes())?;
        file.set_len(new_content.len() as u64)?;
        file.sync_all()?;
        Ok(true)
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let initial_meta = std::fs::symlink_metadata(target)?;
        if initial_meta.file_type().is_symlink() || !initial_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        if initial_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        let mut file = OpenOptions::new().read(true).write(true).open(target)?;
        file.lock()?;
        let fd_meta = file.metadata()?;
        if fd_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        let path_meta = std::fs::symlink_metadata(target)?;
        if path_meta.file_type().is_symlink()
            || path_meta.dev() != fd_meta.dev()
            || path_meta.ino() != fd_meta.ino()
        {
            return Ok(false);
        }
        let bytes = match read_preview(&mut file) {
            Ok(b) => b,
            Err(_) => return Ok(false),
        };
        let Ok(existing) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        if existing.contains('\0') || existing != expected_original {
            return Ok(false);
        }
        let path_meta2 = std::fs::symlink_metadata(target)?;
        if path_meta2.file_type().is_symlink()
            || path_meta2.dev() != fd_meta.dev()
            || path_meta2.ino() != fd_meta.ino()
        {
            return Ok(false);
        }
        file.seek(SeekFrom::Start(0))?;
        file.write_all(new_content.as_bytes())?;
        file.set_len(new_content.len() as u64)?;
        file.sync_all()?;
        Ok(true)
    }
}

/// Transactional local Git configuration writer: records the prior local value of every key
/// before overwriting it, and rolls back all already-written keys in reverse order if any step
/// fails (or if dropped without calling [`Self::commit`]).
pub(crate) struct GitConfigTxn<'a> {
    engine: &'a GitEngine,
    /// `(key, new_value_written, previous_local_value)`
    applied: Vec<(String, String, Option<String>)>,
    committed: bool,
}

impl<'a> GitConfigTxn<'a> {
    pub(crate) fn begin(engine: &'a GitEngine) -> Self {
        Self {
            engine,
            applied: Vec::new(),
            committed: false,
        }
    }

    /// Sets local Git config `key = value`, capturing its prior local value so it can be rolled
    /// back atomically if a subsequent write fails.
    pub(crate) fn set_local(&mut self, key: &str, value: &str) -> Result<()> {
        let previous = self
            .engine
            .git_cmd()
            .profile(GitExecProfile::RawConfig)
            .args(["config", "--local", "--get", key])
            .run_optional_exit0_or_1()?
            .map(|s| s.trim_end_matches(['\r', '\n']).to_string());
        if let Err(e) = self
            .engine
            .git_cmd()
            .profile(GitExecProfile::RawConfig)
            .args(["config", "--local", key, value])
            .run_utf8()
        {
            let rb_err = self.rollback_applied();
            if let Err(re) = rb_err {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Could not roll back earlier Git config changes after '{key}' update failed ({e}): {re}"
                )));
            }
            return Err(e);
        }
        self.applied.push((key.to_string(), value.to_string(), previous));
        Ok(())
    }

    pub(crate) fn commit(mut self) {
        self.committed = true;
    }

    fn rollback_applied(&mut self) -> Result<()> {
        let mut first_err: Option<HedgehogError> = None;
        while let Some((key, written, previous)) = self.applied.pop() {
            let res = if let Some(old) = previous {
                self.engine
                    .git_cmd()
                    .profile(GitExecProfile::RawConfig)
                    .args(["config", "--local", "--fixed-value", &key, &old, &written])
                    .run_utf8()
            } else {
                self.engine
                    .git_cmd()
                    .profile(GitExecProfile::RawConfig)
                    .args(["config", "--local", "--fixed-value", "--unset", &key, &written])
                    .run_utf8()
            };
            if let Err(e) = res
                && first_err.is_none()
            {
                first_err = Some(e);
            }
        }
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

impl Drop for GitConfigTxn<'_> {
    fn drop(&mut self) {
        if !self.committed && !self.applied.is_empty() {
            let _ = self.rollback_applied();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gitflow::GitFlow;
    use crate::models::GitFlowConfig;

    fn test_repo() -> GitEngine {
        let dir = std::env::temp_dir().join(format!("hedgehog_txn_{}", uuid::Uuid::new_v4()));
        let engine = GitEngine::init_repo(&dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Hedgehog CI"),
            ("user.email", "ci@git-hedgehog.app"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", "--local", k, v]).unwrap();
        }
        std::fs::write(engine.repo_path.join("file.txt"), "v1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("initial", false, false).unwrap();
        engine
    }

    #[test]
    fn head_snapshot_detects_branch_switch_at_same_oid_and_commit_advance() {
        let engine = test_repo();
        let snap = HeadSnapshot::capture(&engine).unwrap();
        assert_eq!(snap.branch.as_deref(), Some("main"));
        assert!(snap.oid.is_some());
        snap.verify_unchanged(&engine, "changed").unwrap();

        // Switch to another branch at the exact same OID -> must reject.
        engine.create_branch("other", None, true).unwrap();
        let err = snap
            .verify_unchanged(&engine, "branch switched")
            .expect_err("must detect branch change even when OID is identical");
        assert!(err.to_string().contains("branch switched"));

        // Switch back to main and advance HEAD -> must reject.
        engine.checkout("main").unwrap();
        snap.verify_unchanged(&engine, "changed").unwrap();
        std::fs::write(engine.repo_path.join("file.txt"), "v2\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("second", false, false).unwrap();
        let err = snap
            .verify_unchanged(&engine, "head moved")
            .expect_err("must detect HEAD OID advancement on the same branch");
        assert!(err.to_string().contains("head moved"));

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[test]
    fn file_lock_cleans_up_on_drop_and_commits_atomically() {
        let dir = std::env::temp_dir().join(format!("hedgehog_flock_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("state.txt");
        let lock_path = dir.join("state.txt.lock");
        std::fs::write(&target, "original").unwrap();

        // Dropping an uncommitted lock removes the lockfile and leaves target intact.
        {
            let mut lock = FileLock::acquire(lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
            assert!(lock_path.exists());
            let err = FileLock::acquire(lock_path.clone(), 1, Duration::from_millis(1), "LOCK_BUSY")
                .err()
                .expect("contended acquire must fail");
            assert!(err.to_string().contains("LOCK_BUSY"));
            lock.write_and_close(b"aborted").unwrap();
        }
        assert!(!lock_path.exists(), "lockfile must be cleaned up on Drop");
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "original");

        // Committing replaces target atomically and removes the lockfile.
        let mut lock = FileLock::acquire(lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
        lock.write_and_close(b"committed").unwrap();
        lock.commit_over(&target).unwrap();
        assert!(!lock_path.exists());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "committed");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_phase_locked_commit_rolls_back_secondary_when_primary_rename_fails() {
        let dir = std::env::temp_dir().join(format!("hedgehog_2pc_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let primary = dir.join("primary");
        let primary_lock_path = dir.join("primary.lock");
        let secondary = dir.join("secondary");
        let secondary_lock_path = dir.join("secondary.lock");
        std::fs::write(&primary, b"old-primary").unwrap();
        std::fs::write(&secondary, b"old-secondary").unwrap();

        // Failing primary rename must atomically roll back secondary while primary lock is held.
        let primary_lock =
            FileLock::acquire(primary_lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
        let secondary_lock =
            FileLock::acquire(secondary_lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
        let err = commit_two_phase_locked(
            primary_lock,
            &primary,
            b"new-primary",
            secondary_lock,
            &secondary,
            b"old-secondary",
            b"new-secondary",
            |_, _| {
                Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "injected",
                ))
            },
        )
        .expect_err("injected primary rename failure must return Err");
        assert!(err.to_string().contains("injected"));
        assert_eq!(std::fs::read(&primary).unwrap(), b"old-primary");
        assert_eq!(
            std::fs::read(&secondary).unwrap(),
            b"old-secondary",
            "secondary file must be rolled back to original bytes"
        );
        assert!(!primary_lock_path.exists());
        assert!(!secondary_lock_path.exists());

        // Succeeding commit updates both files and leaves no lockfiles.
        let primary_lock =
            FileLock::acquire(primary_lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
        let secondary_lock =
            FileLock::acquire(secondary_lock_path.clone(), 1, Duration::from_millis(1), "busy").unwrap();
        commit_two_phase_locked(
            primary_lock,
            &primary,
            b"new-primary",
            secondary_lock,
            &secondary,
            b"old-secondary",
            b"new-secondary",
            rename_with_retry,
        )
        .unwrap();
        assert_eq!(std::fs::read(&primary).unwrap(), b"new-primary");
        assert_eq!(std::fs::read(&secondary).unwrap(), b"new-secondary");
        assert!(!primary_lock_path.exists());
        assert!(!secondary_lock_path.exists());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_text_file_cas_writes_when_expected_matches_and_refuses_stale_or_binary() {
        let dir = std::env::temp_dir().join(format!("hedgehog_cas_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("doc.txt");
        std::fs::write(&file, "line1\nline2\n").unwrap();

        assert!(write_text_file_cas(&file, "line1\nline2\n", "line1\nupdated\n").unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "line1\nupdated\n");

        // Stale expected content must return Ok(false) and preserve disk.
        assert!(!write_text_file_cas(&file, "line1\nline2\n", "stale-write\n").unwrap());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "line1\nupdated\n");

        // Binary payload must be rejected with Err and preserve disk.
        assert!(write_text_file_cas(&file, "line1\nupdated\n", "abc\0def").is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "line1\nupdated\n");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_config_txn_rolls_back_on_drop_and_multi_key_errors() {
        let engine = test_repo();

        // 1. Uncommitted drop rolls back both modified and newly added local keys.
        {
            let mut txn = GitConfigTxn::begin(&engine);
            txn.set_local("user.name", "Temporary Name").unwrap();
            txn.set_local("hedgehog.test.ephemeral", "yes").unwrap();
            // Intentionally drop without calling `txn.commit()`.
        }
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "user.name"])
                .unwrap()
                .trim(),
            "Hedgehog CI"
        );
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "hedgehog.test.ephemeral"])
                .run_optional_exit0_or_1()
                .unwrap()
                .is_none(),
            "newly added key must be unset on uncommitted drop"
        );

        // 2. `configure_signing` rolls back `commit.gpgsign` when `user.signingkey` is multi-valued.
        engine
            .run_git(&["config", "--local", "--add", "user.signingkey", "KEY_A"])
            .unwrap();
        engine
            .run_git(&["config", "--local", "--add", "user.signingkey", "KEY_B"])
            .unwrap();
        assert!(
            engine.configure_signing(true, "ssh", Some("KEY_NEW")).is_err(),
            "multi-valued user.signingkey must fail configure_signing"
        );
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "commit.gpgsign"])
                .unwrap()
                .trim(),
            "false",
            "commit.gpgsign must be rolled back after signingkey failure"
        );

        // 3. `GitFlow::init` rolls back earlier gitflow.* keys if a later key fails.
        engine
            .run_git(&["config", "--local", "--add", "gitflow.prefix.release", "rel-a/"])
            .unwrap();
        engine
            .run_git(&["config", "--local", "--add", "gitflow.prefix.release", "rel-b/"])
            .unwrap();
        assert!(
            GitFlow::init(&engine, &GitFlowConfig::default()).is_err(),
            "multi-valued gitflow.prefix.release must fail GitFlow::init"
        );
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "gitflow.branch.master"])
                .run_optional_exit0_or_1()
                .unwrap()
                .is_none(),
            "gitflow.branch.master must be rolled back after later prefix write failure"
        );
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "gitflow.branch.develop"])
                .run_optional_exit0_or_1()
                .unwrap()
                .is_none(),
            "gitflow.branch.develop must be rolled back after later prefix write failure"
        );

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }
}
