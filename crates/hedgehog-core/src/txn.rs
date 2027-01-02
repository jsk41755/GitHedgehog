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
use std::io::Write;
#[cfg(target_os = "windows")]
use std::io::{Seek, SeekFrom};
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

    /// Acquires a kernel-managed exclusive advisory lock (`File::try_lock`) on `path` with a
    /// wall-clock deadline. Unlike unlink-based stale lock reclamation, kernel file locks are
    /// automatically released by the OS on crash and can never be stolen during long operations.
    pub(crate) fn acquire_advisory(path: &Path, timeout: Duration, busy_msg: &str) -> Result<AdvisoryLock> {
        let deadline = Instant::now() + timeout;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(AdvisoryLock { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(HedgehogError::InvalidOperation(busy_msg.to_string()));
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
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

/// RAII kernel-managed advisory lock guard released automatically when dropped or on process exit.
pub(crate) struct AdvisoryLock {
    _file: File,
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
        // exclusive ownership over the pair; surface rollback errors instead of swallowing them.
        let rb_res = FileLock::write_atomic(
            secondary_lock_path,
            secondary_target,
            secondary_original_bytes,
            5,
            Duration::from_millis(10),
            "Could not acquire secondary lock during rollback",
        );
        drop(primary_lock);
        if let Err(rb_err) = rb_res {
            return Err(HedgehogError::InvalidOperation(format!(
                "Primary commit failed ({e}) and secondary rollback also failed ({rb_err})"
            )));
        }
        return Err(e.into());
    }
    primary_lock.armed = false;
    Ok(())
}

/// OS-locked Compare-And-Swap text file writer:
/// - On Windows: acquires an exclusive handle (`share_mode(0)`) with bounded sharing-violation
///   retries (preserving OneDrive/Cloud Files placeholders), verifies non-symlink status AND
///   exact handle-to-path identity via `GetFinalPathNameByHandleW` against `canonicalize(target)`,
///   checks `expected_original`, and writes + `set_len` + `sync_all` WITHOUT releasing the
///   exclusive handle (eliminating external-edit overwrites, torn reads, and symlink-swap TOCTOU),
///   restoring `expected_original` if the write fails mid-way.
/// - On Unix: acquires a bounded `try_lock()` on the target fd, verifies `(dev, ino)` + non-symlink
///   identity before and after reading `expected_original`, writes + `sync_all()`s a sibling temp
///   file preserving file mode bits, re-verifies `(dev, ino)`, and atomically renames over `target`
///   (eliminating both half-written corruption and silent writes into an unlinked old inode).
/// - Returns `Ok(true)` if the file matched `expected_original` and was written + synced,
///   `Ok(false)` if the file was modified externally, locked by another writer, swapped, or became
///   binary/non-UTF-8/oversized, and `Err(...)` on read-only, symlink, or real I/O errors.
pub(crate) fn write_text_file_cas(target: &Path, expected_original: &str, new_content: &str) -> Result<bool> {
    if new_content.contains('\0') {
        return Err(HedgehogError::InvalidOperation(
            "Binary content cannot be saved".into(),
        ));
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;

        let initial_meta = std::fs::symlink_metadata(target)?;
        if initial_meta.file_type().is_symlink() || !initial_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        if initial_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        // Acquire an exclusive handle (`share_mode(0)`) held continuously from CAS read through
        // `write_all` + `set_len` + `sync_all` so no concurrent writer can modify `target` mid-save
        // and no concurrent reader can observe a torn half-written file. Retries briefly for
        // transient AV/indexer read handles while preserving OneDrive / Cloud Files placeholders.
        let mut file = None;
        for attempt in 0..10 {
            match OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(target)
            {
                Ok(f) => {
                    file = Some(f);
                    break;
                }
                Err(e) if matches!(e.raw_os_error(), Some(32) | Some(33)) => {
                    if attempt + 1 < 10 {
                        std::thread::sleep(Duration::from_millis(15));
                    } else {
                        return Ok(false);
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        let mut file = file.expect("open loop returned or broke with file");
        let after_meta = std::fs::symlink_metadata(target)?;
        if after_meta.file_type().is_symlink() || !after_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        // Verify the opened handle resolves to the exact canonical path of `target` (blocks
        // symlink-swap TOCTOU even if swapped to a symlink before `open()` and swapped back).
        let Some(handle_path) = windows_handle_final_path(file.as_raw_handle()) else {
            return Ok(false);
        };
        let Ok(target_canon) = std::fs::canonicalize(target) else {
            return Ok(false);
        };
        if !handle_path
            .to_string_lossy()
            .eq_ignore_ascii_case(&target_canon.to_string_lossy())
        {
            return Ok(false);
        }
        let fd_meta = file.metadata()?;
        if !fd_meta.is_file() {
            return Err(HedgehogError::InvalidOperation(
                "Only regular files can be edited".into(),
            ));
        }
        if fd_meta.permissions().readonly() {
            return Err(HedgehogError::InvalidOperation("The file is read-only".into()));
        }
        let bytes = match read_preview(&mut file) {
            Ok(b) => b,
            Err(HedgehogError::InvalidOperation(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        let Ok(existing) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        if existing.contains('\0') || existing != expected_original {
            return Ok(false);
        }

        let write_res: std::io::Result<()> = (|| {
            file.seek(SeekFrom::Start(0))?;
            file.write_all(new_content.as_bytes())?;
            file.set_len(new_content.len() as u64)?;
            file.sync_all()
        })();
        if let Err(e) = write_res {
            let _ = (|| -> std::io::Result<()> {
                file.seek(SeekFrom::Start(0))?;
                file.write_all(expected_original.as_bytes())?;
                file.set_len(expected_original.len() as u64)?;
                file.sync_all()
            })();
            return Err(e.into());
        }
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
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            match file.try_lock() {
                Ok(()) => break,
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Ok(false);
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
            }
        }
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
            Err(HedgehogError::InvalidOperation(_)) => return Ok(false),
            Err(e) => return Err(e),
        };
        let Ok(existing) = String::from_utf8(bytes) else {
            return Ok(false);
        };
        if existing.contains('\0') || existing != expected_original {
            return Ok(false);
        }

        let parent = target.parent().ok_or_else(|| {
            HedgehogError::InvalidOperation("Cannot determine target parent directory".into())
        })?;
        let tmp_name = format!(".hedgehog-cas-{}.tmp", uuid::Uuid::new_v4().simple());
        let mut tmp_lock = FileLock::acquire(
            parent.join(tmp_name),
            1,
            Duration::from_millis(1),
            "Could not create temporary save file",
        )?;
        tmp_lock.write_and_close(new_content.as_bytes())?;
        std::fs::set_permissions(tmp_lock.path(), fd_meta.permissions())?;

        let path_meta2 = std::fs::symlink_metadata(target)?;
        if path_meta2.file_type().is_symlink()
            || path_meta2.dev() != fd_meta.dev()
            || path_meta2.ino() != fd_meta.ino()
        {
            return Ok(false);
        }
        tmp_lock.commit_over(target)?;
        Ok(true)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PriorLocalConfig {
    Missing,
    /// Valueless boolean key (e.g. `[commit]\n\tgpgsign`), semantically equivalent to `"true"`.
    Valueless,
    /// Prior local value contained non-UTF-8 bytes (e.g. CP949/Latin-1): stores exact raw bytes
    /// (plus the captured raw config line on Windows) so rollback restores the exact bytes.
    NonUtf8 {
        raw_value: Vec<u8>,
        raw_line: Option<Vec<u8>>,
    },
    Value(String),
}

/// Canonicalizes a Git config key matching Git's own casing rules:
/// `<section>` and `<variable>` are ASCII case-insensitive, while `<subsection>` (everything
/// between the first and last `.` in a 3+ part key like `branch.Feature/Foo.remote`) is
/// strictly case-sensitive.
pub(crate) fn canonicalize_git_config_key(key: &str) -> String {
    match (key.find('.'), key.rfind('.')) {
        (Some(first), Some(last)) if first < last => format!(
            "{}.{}.{}",
            key[..first].to_ascii_lowercase(),
            &key[first + 1..last],
            key[last + 1..].to_ascii_lowercase()
        ),
        _ => key.to_ascii_lowercase(),
    }
}

/// Reads all local Git config entries in a single `git config --local --list --null` invocation,
/// preserving valueless boolean entries (`commit.gpgsign` with no `\n`), multiline values with
/// trailing newlines, and exact subsection casing.
fn read_all_local_config(engine: &GitEngine) -> Result<std::collections::HashMap<String, PriorLocalConfig>> {
    let output = engine
        .git_cmd()
        .profile(GitExecProfile::RawConfig)
        .args(["config", "--local", "--list", "--null"])
        .output()?;
    if !output.status.success() {
        return Err(HedgehogError::GitCommandFailed {
            command: "git config --local --list --null".into(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        });
    }
    let mut map = std::collections::HashMap::new();
    for rec in output.stdout.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        if let Some(nl_pos) = rec.iter().position(|&b| b == b'\n') {
            let k = canonicalize_git_config_key(&String::from_utf8_lossy(&rec[..nl_pos]));
            let prior = match std::str::from_utf8(&rec[nl_pos + 1..]) {
                Ok(s) => PriorLocalConfig::Value(s.to_owned()),
                Err(_) => PriorLocalConfig::NonUtf8 {
                    raw_value: rec[nl_pos + 1..].to_vec(),
                    raw_line: None,
                },
            };
            map.insert(k, prior);
        } else {
            let k = canonicalize_git_config_key(&String::from_utf8_lossy(rec));
            map.insert(k, PriorLocalConfig::Valueless);
        }
    }
    Ok(map)
}

/// Transactional local Git configuration writer: snapshots all local config keys once, records
/// the prior local value of every modified key before overwriting it, and rolls back all
/// already-written keys in reverse order if any step fails (or if dropped uncommitted).
pub(crate) struct GitConfigTxn<'a> {
    engine: &'a GitEngine,
    prior_snapshot: Option<std::collections::HashMap<String, PriorLocalConfig>>,
    /// `(key, new_value_written, previous_local_value)`
    applied: Vec<(String, String, PriorLocalConfig)>,
    committed: bool,
}

impl<'a> GitConfigTxn<'a> {
    pub(crate) fn begin(engine: &'a GitEngine) -> Self {
        Self {
            engine,
            prior_snapshot: None,
            applied: Vec::new(),
            committed: false,
        }
    }

    /// Sets local Git config `key = value`, capturing its prior local value so it can be rolled
    /// back atomically if a subsequent write fails.
    pub(crate) fn set_local(&mut self, key: &str, value: &str) -> Result<()> {
        if self.prior_snapshot.is_none() {
            match read_all_local_config(self.engine) {
                Ok(snap) => self.prior_snapshot = Some(snap),
                Err(e) => {
                    if let Err(re) = self.rollback_applied() {
                        return Err(HedgehogError::InvalidOperation(format!(
                            "Could not roll back earlier Git config changes after reading '{key}' failed ({e}): {re}"
                        )));
                    }
                    return Err(e);
                }
            }
        }
        let canon = canonicalize_git_config_key(key);
        let mut previous = self
            .prior_snapshot
            .as_ref()
            .and_then(|m| m.get(&canon))
            .cloned()
            .unwrap_or(PriorLocalConfig::Missing);
        if let PriorLocalConfig::NonUtf8 { ref mut raw_line, .. } = previous
            && raw_line.is_none()
            && let Ok(cfg_bytes) = std::fs::read(self.engine.git_common_dir().join("config"))
        {
            *raw_line = extract_last_raw_config_line(&cfg_bytes, &canon);
        }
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
        if let Some(ref mut snap) = self.prior_snapshot {
            snap.insert(canon, PriorLocalConfig::Value(value.to_string()));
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
            // Guard against Git's `config <key> <old> <pattern>` appending a duplicate multi-value
            // entry if a concurrent process already changed `<key>` away from `written`.
            let current_raw = self
                .engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--null", "--get-all", &key])
                .run_optional_exit0_or_1();
            let matches_written = match current_raw {
                Ok(Some(raw)) => {
                    let vals: Vec<&str> = raw.split('\0').filter(|s| !s.is_empty()).collect();
                    vals.len() == 1 && vals[0] == written
                }
                Ok(None) => false,
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                    continue;
                }
            };
            if !matches_written {
                continue;
            }
            let res = match previous {
                PriorLocalConfig::Value(old) => self
                    .engine
                    .git_cmd()
                    .profile(GitExecProfile::RawConfig)
                    .args(["config", "--local", "--fixed-value", &key, &old, &written])
                    .run_utf8(),
                PriorLocalConfig::Valueless => self
                    .engine
                    .git_cmd()
                    .profile(GitExecProfile::RawConfig)
                    .args(["config", "--local", "--fixed-value", &key, "true", &written])
                    .run_utf8(),
                PriorLocalConfig::Missing => self
                    .engine
                    .git_cmd()
                    .profile(GitExecProfile::RawConfig)
                    .args(["config", "--local", "--fixed-value", "--unset", &key, &written])
                    .run_utf8(),
                PriorLocalConfig::NonUtf8 { raw_value, raw_line } => {
                    self.restore_non_utf8_config(&key, &written, &raw_value, raw_line.as_deref())
                }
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

    fn restore_non_utf8_config(
        &self,
        key: &str,
        written: &str,
        raw_value: &[u8],
        raw_line: Option<&[u8]>,
    ) -> Result<String> {
        #[cfg(unix)]
        {
            let _ = raw_line;
            use std::os::unix::ffi::OsStrExt;
            self.engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--fixed-value", key])
                .arg(std::ffi::OsStr::from_bytes(raw_value))
                .arg(written)
                .run_utf8()
        }
        #[cfg(target_os = "windows")]
        {
            let _ = raw_value;
            let Some(saved_line) = raw_line else {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Could not locate original raw config line to roll back '{key}'"
                )));
            };
            let config_path = self.engine.git_common_dir().join("config");
            let mut lock = FileLock::acquire(
                self.engine.git_common_dir().join("config.lock"),
                20,
                Duration::from_millis(15),
                "Could not acquire .git/config.lock while rolling back non-UTF-8 config",
            )?;
            let live_bytes = std::fs::read(&config_path)?;
            let canon = canonicalize_git_config_key(key);
            let Some(updated) = replace_last_raw_config_line(&live_bytes, &canon, written, saved_line) else {
                return Err(HedgehogError::InvalidOperation(format!(
                    "Could not match written config line for '{key}' during non-UTF-8 rollback"
                )));
            };
            lock.write_and_close(&updated)?;
            lock.commit_over(&config_path)?;
            Ok(String::new())
        }
    }
}

#[cfg(target_os = "windows")]
fn windows_handle_final_path(handle: std::os::windows::io::RawHandle) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFinalPathNameByHandleW(
            h_file: *mut std::ffi::c_void,
            lpsz_file_path: *mut u16,
            cch_file_path: u32,
            dw_flags: u32,
        ) -> u32;
    }

    let mut buf = vec![0u16; 512];
    loop {
        let len = unsafe { GetFinalPathNameByHandleW(handle.cast(), buf.as_mut_ptr(), buf.len() as u32, 0) };
        if len == 0 {
            return None;
        }
        let len = len as usize;
        if len < buf.len() {
            return Some(PathBuf::from(OsString::from_wide(&buf[..len])));
        }
        buf.resize(len + 1, 0);
    }
}

fn parse_config_section_header(line: &[u8]) -> Option<String> {
    let trimmed = trim_ascii_bytes(line);
    let inner = trimmed.strip_prefix(b"[")?;
    let end = inner.iter().position(|&b| b == b']')?;
    let header = trim_ascii_bytes(&inner[..end]);
    if let Some(q_start) = header.iter().position(|&b| b == b'"') {
        let sec = std::str::from_utf8(trim_ascii_bytes(&header[..q_start]))
            .ok()?
            .to_ascii_lowercase();
        let after_q = &header[q_start + 1..];
        let mut sub = Vec::with_capacity(after_q.len());
        let mut i = 0;
        let mut closed = false;
        while i < after_q.len() {
            match after_q[i] {
                b'\\' if i + 1 < after_q.len() => {
                    sub.push(after_q[i + 1]);
                    i += 2;
                }
                b'"' => {
                    closed = true;
                    break;
                }
                b => {
                    sub.push(b);
                    i += 1;
                }
            }
        }
        if !closed {
            return None;
        }
        let sub_str = String::from_utf8_lossy(&sub);
        Some(format!("{sec}.{sub_str}"))
    } else {
        Some(std::str::from_utf8(header).ok()?.to_ascii_lowercase())
    }
}

fn trim_ascii_bytes(mut s: &[u8]) -> &[u8] {
    while let Some(&first) = s.first() {
        if first.is_ascii_whitespace() {
            s = &s[1..];
        } else {
            break;
        }
    }
    while let Some(&last) = s.last() {
        if last.is_ascii_whitespace() {
            s = &s[..s.len() - 1];
        } else {
            break;
        }
    }
    s
}

fn find_last_raw_config_line_span(cfg_bytes: &[u8], canon_key: &str) -> Option<(usize, usize)> {
    let mut cur_section: Option<String> = None;
    let mut offset = 0usize;
    let mut last_match: Option<(usize, usize)> = None;
    for raw_line in cfg_bytes.split_inclusive(|&b| b == b'\n') {
        let line_start = offset;
        offset += raw_line.len();
        let trimmed = trim_ascii_bytes(raw_line);
        if trimmed.is_empty() || trimmed.starts_with(b"#") || trimmed.starts_with(b";") {
            continue;
        }
        if trimmed.starts_with(b"[") {
            cur_section = parse_config_section_header(trimmed);
            continue;
        }
        let Some(ref sec) = cur_section else {
            continue;
        };
        let var_end = trimmed
            .iter()
            .position(|&b| b == b'=' || b.is_ascii_whitespace())
            .unwrap_or(trimmed.len());
        let Ok(var) = std::str::from_utf8(&trimmed[..var_end]) else {
            continue;
        };
        if !var.is_empty() {
            let full = format!("{sec}.{}", var.to_ascii_lowercase());
            if full == canon_key {
                last_match = Some((line_start, offset));
            }
        }
    }
    last_match
}

fn extract_last_raw_config_line(cfg_bytes: &[u8], canon_key: &str) -> Option<Vec<u8>> {
    let (start, end) = find_last_raw_config_line_span(cfg_bytes, canon_key)?;
    Some(cfg_bytes[start..end].to_vec())
}

#[cfg(target_os = "windows")]
fn replace_last_raw_config_line(
    cfg_bytes: &[u8],
    canon_key: &str,
    expected_written: &str,
    replacement_line: &[u8],
) -> Option<Vec<u8>> {
    let (start, end) = find_last_raw_config_line_span(cfg_bytes, canon_key)?;
    let existing_line = &cfg_bytes[start..end];
    let eq_pos = existing_line.iter().position(|&b| b == b'=')?;
    let rhs = trim_ascii_bytes(&existing_line[eq_pos + 1..]);
    let rhs_unquoted = rhs
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""))
        .unwrap_or(rhs);
    if rhs_unquoted != expected_written.as_bytes() && rhs != expected_written.as_bytes() {
        return None;
    }
    let mut out = Vec::with_capacity(cfg_bytes.len() + replacement_line.len());
    out.extend_from_slice(&cfg_bytes[..start]);
    out.extend_from_slice(replacement_line);
    if !replacement_line.ends_with(b"\n") && existing_line.ends_with(b"\n") {
        out.push(b'\n');
    }
    out.extend_from_slice(&cfg_bytes[end..]);
    Some(out)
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
        assert!(
            !engine
                .git_cmd()
                .args(["show-ref", "--verify", "--quiet", "refs/heads/develop"])
                .run_bool_exit0_or_1()
                .unwrap(),
            "develop branch must not be created when GitFlow::init config transaction fails"
        );

        // 4. Valueless boolean `[commit]\n\tgpgsign` (= true) must NOT roll back to empty (`false`),
        //    and `read_repo_config` must recognize it as `signing_enabled == true`.
        let cfg_path = engine.git_dir().join("config");
        let existing_cfg = std::fs::read_to_string(&cfg_path).unwrap();
        let cleaned_cfg: String = existing_cfg
            .lines()
            .filter(|l| !l.to_ascii_lowercase().contains("gpgsign"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&cfg_path, format!("{cleaned_cfg}\n[commit]\n\tgpgsign\n")).unwrap();
        assert!(
            engine.read_repo_config().signing_enabled,
            "valueless [commit]\\n\\tgpgsign must be recognized as signing_enabled=true"
        );
        assert!(
            engine.configure_signing(false, "ssh", Some("KEY_NEW")).is_err(),
            "multi-valued user.signingkey must fail configure_signing"
        );
        assert!(
            engine.read_repo_config().signing_enabled,
            "rolling back valueless commit.gpgsign must preserve true (never corrupt to false)"
        );

        // 5. Case-sensitive Git subsections (`[gitflow "Branch"]` != `[gitflow "branch"]`):
        //    rolling back `gitflow.branch.master` must unset it rather than copying `Branch`'s value.
        engine
            .run_git(&["config", "--local", "gitflow.Branch.master", "legacy"])
            .unwrap();
        {
            let mut txn = GitConfigTxn::begin(&engine);
            txn.set_local("gitflow.branch.master", "main").unwrap();
            // Drop uncommitted -> must unset `gitflow.branch.master` without touching `Branch`.
        }
        assert!(
            engine
                .git_cmd()
                .profile(GitExecProfile::RawConfig)
                .args(["config", "--local", "--get", "gitflow.branch.master"])
                .run_optional_exit0_or_1()
                .unwrap()
                .is_none(),
            "rollback must unset gitflow.branch.master instead of matching gitflow.Branch.master"
        );
        assert_eq!(
            engine
                .run_git(&["config", "--local", "--get", "gitflow.Branch.master"])
                .unwrap()
                .trim(),
            "legacy"
        );

        // 6. CP949 / non-UTF-8 `user.name` in `.git/config`: failed `configure_identity` rollback
        //    must restore the exact original CP949 bytes bit-for-bit (never leave new name or U+FFFD).
        let _ = engine.run_git(&["config", "--local", "--unset-all", "user.name"]);
        let cp949_hong: &[u8] = b"\xc8\xab\xb1\xe6\xb5\xbf";
        let cfg_path = engine.git_common_dir().join("config");
        let mut raw_cfg = std::fs::read(&cfg_path).unwrap();
        if !raw_cfg.ends_with(b"\n") {
            raw_cfg.push(b'\n');
        }
        raw_cfg.extend_from_slice(b"[user]\n\tname = ");
        raw_cfg.extend_from_slice(cp949_hong);
        raw_cfg.extend_from_slice(b"\n");
        std::fs::write(&cfg_path, &raw_cfg).unwrap();
        {
            let mut txn = GitConfigTxn::begin(&engine);
            txn.set_local("user.name", "Temporary Name").unwrap();
            // Simulate subsequent key failure by dropping uncommitted.
        }
        let restored_out = engine
            .git_cmd()
            .profile(GitExecProfile::RawConfig)
            .args(["config", "--local", "--get", "user.name"])
            .output()
            .unwrap();
        assert!(restored_out.status.success());
        let restored_bytes = restored_out
            .stdout
            .strip_suffix(b"\n")
            .unwrap_or(&restored_out.stdout)
            .strip_suffix(b"\r")
            .unwrap_or(
                restored_out
                    .stdout
                    .strip_suffix(b"\n")
                    .unwrap_or(&restored_out.stdout),
            );
        assert_eq!(
            restored_bytes, cp949_hong,
            "CP949 user.name bytes must be restored bit-for-bit after rollback"
        );

        // 7. Kernel advisory lock blocks concurrent acquisition until dropped.
        let lock_path = engine.git_common_dir().join("test-advisory.lock");
        let guard = FileLock::acquire_advisory(&lock_path, Duration::from_millis(50), "BUSY").unwrap();
        assert!(
            FileLock::acquire_advisory(&lock_path, Duration::from_millis(40), "BUSY")
                .err()
                .is_some_and(|e| e.to_string().contains("BUSY"))
        );
        drop(guard);
        let _guard2 = FileLock::acquire_advisory(&lock_path, Duration::from_millis(50), "BUSY").unwrap();

        let _ = std::fs::remove_dir_all(&engine.repo_path);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_write_text_file_cas_retry_never_overwrites_concurrent_external_edit() {
        use std::io::{Seek as _, SeekFrom, Write as _};
        use std::os::windows::fs::OpenOptionsExt as _;

        let dir = std::env::temp_dir().join(format!("hedgehog_wincas_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("note.txt");

        // Run 5 deterministic iterations: an external writer holds the file open with shared read
        // access while our CAS write enters its retry loop, writes external changes, and closes
        // the handle. Exclusive `share_mode(0)` prevents our writer from reading stale bytes before
        // the external edit lands, so it MUST detect the conflict and NEVER clobber external work.
        for iter in 0..5 {
            std::fs::write(&target, "initial-v1\n").unwrap();
            let mut ext_handle = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0x1 | 0x2) // FILE_SHARE_READ | FILE_SHARE_WRITE
                .open(&target)
                .unwrap();

            let target_bg = target.clone();
            let cas_thread = std::thread::spawn(move || {
                write_text_file_cas(&target_bg, "initial-v1\n", "app-stale-edit\n")
            });

            // Let `write_text_file_cas` hit the sharing violation and retry at least once.
            std::thread::sleep(Duration::from_millis(30));
            ext_handle.seek(SeekFrom::Start(0)).unwrap();
            ext_handle.set_len(0).unwrap();
            ext_handle.write_all(b"external-winner\n").unwrap();
            ext_handle.sync_all().unwrap();
            drop(ext_handle);

            let res = cas_thread.join().unwrap();
            assert!(
                matches!(res, Ok(false)),
                "iter {iter}: expected Ok(false) CAS conflict when external editor wrote during retry, got: {res:?}"
            );
            assert_eq!(
                std::fs::read_to_string(&target).unwrap(),
                "external-winner\n",
                "iter {iter}: external edit must never be overwritten"
            );
        }
        // Uncontended matching CAS write succeeds cleanly with Ok(true).
        assert!(write_text_file_cas(&target, "external-winner\n", "clean-v2\n").unwrap());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "clean-v2\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
