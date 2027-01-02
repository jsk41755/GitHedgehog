//! Pure on-device storage for Multi-Repo Workspaces and Saved Patches.
//!
//! All data remains strictly local under the OS user's application data directory
//! (`offline_db.json` + per-patch body sidecars under `offline_patches/`).

use anyhow::{anyhow, ensure};
use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::cmp::{Ordering, Reverse};
use std::collections::{BinaryHeap, VecDeque};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead as _, BufReader, BufWriter, Read as _, Seek as _, SeekFrom, Write as _};
use std::path::{Path, PathBuf};

/// Owner identifier for all local on-device records (kept compatible with existing `offline_db.json`).
pub const LOCAL_USER_ID: &str = "local-hedgehog-user";

const RAW_PATCH_BASE64_HEADER: &str = "HEDGEHOG-RAW-PATCH-BASE64-V1\n";
const RAW_PATCH_BASE64_HEADER_CRLF: &str = "HEDGEHOG-RAW-PATCH-BASE64-V1\r\n";

fn decode_base64_payload(encoded: &str) -> Option<Vec<u8>> {
    let mut vals: Vec<u8> = Vec::with_capacity(encoded.len());
    let mut pad: usize = 0;
    for b in encoded.bytes() {
        if b.is_ascii_whitespace() {
            continue;
        }
        if b == b'=' {
            pad += 1;
            if pad > 2 {
                return None;
            }
            continue;
        }
        if pad > 0 {
            return None;
        }
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        vals.push(v);
    }
    let total = vals.len() + pad;
    if vals.len() < 2 || total % 4 == 1 || (pad > 0 && !total.is_multiple_of(4)) {
        return None;
    }
    let mut out = Vec::with_capacity((vals.len() * 3) / 4);
    let (chunks, remainder) = vals.as_chunks::<4>();
    for c in chunks {
        out.push((c[0] << 2) | (c[1] >> 4));
        out.push((c[1] << 4) | (c[2] >> 2));
        out.push((c[2] << 6) | c[3]);
    }
    match remainder {
        [] => {}
        [a, b] => {
            if (b & 0x0f) != 0 {
                return None;
            }
            out.push((a << 2) | (b >> 4));
        }
        [a, b, c] => {
            if (c & 0x03) != 0 {
                return None;
            }
            out.push((a << 2) | (b >> 4));
            out.push((b << 4) | (c >> 2));
        }
        _ => return None,
    }
    (!out.is_empty()).then_some(out)
}

/// Parses `@@ -old_start[,old_count] +new_start[,new_count] @@` returning `(old_count, new_count)`.
fn parse_unified_hunk_counts(line: &[u8]) -> Option<(usize, usize)> {
    let rest = line.strip_prefix(b"@@ -")?;
    let close_pos = rest.windows(3).position(|w| w == b" @@")?;
    let range_spec = std::str::from_utf8(&rest[..close_pos]).ok()?;
    let mut parts = range_spec.split(' ');
    let old_part = parts.next()?;
    let new_part = parts.next()?.strip_prefix('+')?;
    if parts.next().is_some() {
        return None;
    }
    let parse_count = |spec: &str| -> Option<usize> {
        if let Some((start, count)) = spec.split_once(',') {
            let _start: usize = start.parse().ok()?;
            count.parse().ok()
        } else {
            let _start: usize = spec.parse().ok()?;
            Some(1)
        }
    };
    Some((parse_count(old_part)?, parse_count(new_part)?))
}

fn is_empty_or_zero_git_oid(oid: &str) -> bool {
    !oid.is_empty()
        && (oid.bytes().all(|b| b == b'0') || oid.starts_with("e69de29") || oid.starts_with("473a0f4"))
}

/// Verifies byte-for-byte that `bytes` is a syntactically complete unified diff (handling
/// arbitrary non-UTF-8 line content cleanly). Rejects diffs truncated mid-line (missing final
/// `\n`), mid-header, after `---`/`+++`, after a non-empty `index` line, or mid-hunk where
/// observed old/new line counts fall short of the `@@ -a,b +c,d @@` declaration.
fn is_complete_unified_diff_bytes(bytes: &[u8]) -> bool {
    if bytes.is_empty() || !bytes.ends_with(b"\n") {
        return false;
    }
    let body = &bytes[..bytes.len() - 1];
    let lines: Vec<&[u8]> = body
        .split(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\r").unwrap_or(l))
        .collect();

    struct Section {
        saw_file_headers: bool,
        saw_meta_only: bool,
        index_needs_body: bool,
        hunk_count: usize,
        active_hunk: Option<(usize, usize, usize, usize)>,
        in_binary_patch: bool,
        binary_block_started: bool,
        binary_data_lines: usize,
    }

    impl Section {
        fn new() -> Self {
            Self {
                saw_file_headers: false,
                saw_meta_only: false,
                index_needs_body: false,
                hunk_count: 0,
                active_hunk: None,
                in_binary_patch: false,
                binary_block_started: false,
                binary_data_lines: 0,
            }
        }

        fn finish_hunk(&mut self) -> bool {
            if let Some((exp_old, exp_new, seen_old, seen_new)) = self.active_hunk.take() {
                seen_old == exp_old && seen_new == exp_new
            } else {
                true
            }
        }

        fn finish(mut self) -> bool {
            if !self.finish_hunk() {
                return false;
            }
            if self.in_binary_patch {
                return self.binary_block_started && self.binary_data_lines > 0;
            }
            if self.saw_file_headers && self.hunk_count == 0 {
                return false;
            }
            if self.index_needs_body && self.hunk_count == 0 {
                return false;
            }
            self.hunk_count > 0 || self.saw_meta_only
        }
    }

    let mut sections: usize = 0;
    let mut cur: Option<Section> = None;

    for &line in &lines {
        if let Some(sec) = cur.as_mut()
            && let Some((exp_old, exp_new, ref mut seen_old, ref mut seen_new)) = sec.active_hunk
        {
            if *seen_old < exp_old || *seen_new < exp_new {
                if line.starts_with(b" ") {
                    *seen_old += 1;
                    *seen_new += 1;
                } else if line.starts_with(b"-") {
                    *seen_old += 1;
                } else if line.starts_with(b"+") {
                    *seen_new += 1;
                } else if line.starts_with(b"\\ ") {
                    // `\ No newline at end of file` marker does not count toward line totals.
                } else {
                    return false;
                }
                if *seen_old > exp_old || *seen_new > exp_new {
                    return false;
                }
                continue;
            }
            // Exact line count reached; allow trailing `\ No newline at end of file` before closing.
            if line.starts_with(b"\\ ") {
                continue;
            }
            if !sec.finish_hunk() {
                return false;
            }
        }

        if line.starts_with(b"diff --git ") {
            if let Some(prev) = cur.take() {
                if !prev.finish() {
                    return false;
                }
                sections += 1;
            }
            cur = Some(Section::new());
            continue;
        }

        if cur.is_none() {
            if line.starts_with(b"--- ") {
                let mut sec = Section::new();
                sec.saw_file_headers = true;
                cur = Some(sec);
                continue;
            }
            // Allow leading email/format-patch metadata before `diff --git` only if non-empty diff follows.
            continue;
        }

        let sec = cur.as_mut().expect("section active");
        if sec.in_binary_patch {
            if line.starts_with(b"literal ") || line.starts_with(b"delta ") {
                sec.binary_block_started = true;
            } else if !line.is_empty() {
                sec.binary_data_lines += 1;
            }
            continue;
        }

        if line.starts_with(b"@@ ") {
            let Some((exp_old, exp_new)) = parse_unified_hunk_counts(line) else {
                return false;
            };
            sec.hunk_count += 1;
            sec.active_hunk = Some((exp_old, exp_new, 0, 0));
        } else if line.starts_with(b"--- ") || line.starts_with(b"+++ ") {
            sec.saw_file_headers = true;
        } else if line.starts_with(b"Binary files ") {
            sec.saw_meta_only = true;
            sec.index_needs_body = false;
        } else if line.starts_with(b"GIT binary patch") {
            sec.in_binary_patch = true;
            sec.saw_meta_only = true;
            sec.index_needs_body = false;
        } else if line.starts_with(b"index ") {
            if let Ok(rest) = std::str::from_utf8(&line[6..])
                && let Some(oids) = rest.split_whitespace().next()
                && let Some((a, b)) = oids.split_once("..")
                && a != b
                && !(is_empty_or_zero_git_oid(a) && is_empty_or_zero_git_oid(b))
            {
                sec.index_needs_body = true;
            }
        } else if line.starts_with(b"rename to ")
            || line.starts_with(b"copy to ")
            || line.starts_with(b"new mode ")
            || line.starts_with(b"new file mode ")
            || line.starts_with(b"deleted file mode ")
        {
            // Pure rename/copy/mode-change/empty-file sections are valid without hunks unless
            // `index a..b` indicates non-empty content changes (checked via `index_needs_body`).
            sec.saw_meta_only = true;
        }
    }

    if let Some(last) = cur.take() {
        if !last.finish() {
            return false;
        }
        sections += 1;
    }
    sections > 0
}

/// Validates that a stored patch body is non-empty, contains no NUL bytes, and (if wrapped
/// with the Base64 raw-patch header) holds a decodable Base64 payload.
fn is_valid_patch_body(content: &str) -> bool {
    if content.trim().is_empty() || content.contains('\0') {
        return false;
    }
    if let Some(encoded) = content
        .strip_prefix(RAW_PATCH_BASE64_HEADER)
        .or_else(|| content.strip_prefix(RAW_PATCH_BASE64_HEADER_CRLF))
    {
        return decode_base64_payload(encoded).is_some();
    }
    true
}

/// Returns `true` when `content` is a complete, non-truncated Git patch payload produced by
/// `export_wip_patch` (either a complete unified diff or a `HEDGEHOG-RAW-PATCH-BASE64-V1`
/// envelope whose decoded bytes are a complete unified diff). Used to distinguish a valid
/// backup from a UTF-8-decodable corrupted or mid-hunk truncated sidecar file without
/// breaking plain-text test fixtures.
fn looks_like_structured_patch(content: &str) -> bool {
    if content.trim().is_empty() || content.contains('\0') {
        return false;
    }
    if let Some(encoded) = content
        .strip_prefix(RAW_PATCH_BASE64_HEADER)
        .or_else(|| content.strip_prefix(RAW_PATCH_BASE64_HEADER_CRLF))
    {
        return decode_base64_payload(encoded)
            .is_some_and(|decoded| is_complete_unified_diff_bytes(&decoded));
    }
    is_complete_unified_diff_bytes(content.as_bytes())
}

/// Returns `true` if `candidate` is at least as valid as `reference` (i.e. valid patch body,
/// and if `reference` is a structured Git patch, `candidate` must also be a structured Git patch).
fn sidecar_is_valid_against(candidate: &str, reference: &str) -> bool {
    if !is_valid_patch_body(candidate) {
        return false;
    }
    if looks_like_structured_patch(reference) {
        looks_like_structured_patch(candidate)
    } else {
        true
    }
}

enum RollbackOp {
    RemoveCreated(PathBuf),
    RestoreRename { orig: PathBuf, moved: PathBuf },
}

/// Multi-repo Workspace persisted locally.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkspaceRecord {
    pub id: String,
    #[serde(default = "default_local_user_id")]
    pub user_id: String,
    pub name: String,
    pub description: String,
    pub repo_paths: Vec<String>,
    pub updated_at: i64,
}

/// Local Saved Patch metadata (and body when loading/saving a single patch).
/// Keyset-ordering fields (`created_at`, `id`, `author_id`) are serialized first so streaming
/// keyset pagination can skip records before a cursor without allocating remaining string fields.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPatchRecord {
    pub created_at: i64,
    pub id: String,
    #[serde(default = "default_local_user_id")]
    pub author_id: String,
    pub share_code: String,
    pub title: String,
    pub description: String,
    pub repo_name: String,
    pub base_branch: String,
    #[serde(default)]
    pub author_email: String,
    #[serde(default)]
    pub patch_content: String,
}

/// Keyset cursor for paginating saved patches ordered by `(created_at DESC, id DESC)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPageCursor {
    pub created_at: i64,
    pub id: String,
}

impl PatchPageCursor {
    pub fn from_record(record: &CloudPatchRecord) -> Self {
        Self {
            created_at: record.created_at,
            id: record.id.clone(),
        }
    }
}

fn default_local_user_id() -> String {
    LOCAL_USER_ID.to_string()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct LocalDb {
    /// Emitted before `cloud_patches` when written by `LocalDb::update_inner` in descending
    /// `(created_at DESC, id DESC)` order so `list_patches_after` can stream and stop early.
    #[serde(default)]
    patches_sorted: bool,
    #[serde(default)]
    workspaces: Vec<WorkspaceRecord>,
    #[serde(default)]
    cloud_patches: Vec<CloudPatchRecord>,
}

/// Pure local persistence manager for Workspaces and Saved Patches.
#[derive(Debug, Clone)]
pub struct LocalStore {
    dir: PathBuf,
}

impl Default for LocalStore {
    fn default() -> Self {
        Self::new()
    }
}

impl LocalStore {
    pub fn new() -> Self {
        Self {
            dir: Self::default_data_dir(),
        }
    }

    pub fn in_dir(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn default_data_dir() -> PathBuf {
        directories::ProjectDirs::from("io", "githedgehog", "GitHedgehog")
            .map(|d| d.data_local_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from(".git-hedgehog"))
    }

    pub fn data_dir(&self) -> &Path {
        &self.dir
    }

    pub fn load_workspaces(&self) -> anyhow::Result<Vec<WorkspaceRecord>> {
        let _lock = Self::acquire_shared_lock(&self.dir)?;
        let mut list = LocalDb::load(&self.dir)?.workspaces;
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| a.id.cmp(&b.id)));
        Ok(list)
    }

    pub fn save_workspace(&self, mut ws: WorkspaceRecord) -> anyhow::Result<()> {
        ws.user_id = LOCAL_USER_ID.to_string();
        LocalDb::update(&self.dir, |db| {
            db.workspaces.retain(|w| w.id != ws.id);
            db.workspaces.insert(0, ws);
        })
    }

    pub fn delete_workspace(&self, id: &str) -> anyhow::Result<()> {
        LocalDb::update(&self.dir, |db| {
            db.workspaces.retain(|w| w.id != id);
        })
    }

    /// Lists saved patch metadata ordered by `(created_at DESC, id DESC)` using keyset pagination.
    /// Patch bodies are kept on disk in per-file sidecars and cleared from returned list rows.
    /// Uses streaming early-stop deserialization on sorted `offline_db.json` (reading only ~51
    /// records for page 1 even with 50k+ patches) and a zero-copy bounded top-K heap fallback
    /// for unsorted legacy files.
    pub fn list_patches_after(
        &self,
        cursor: Option<&PatchPageCursor>,
        limit: usize,
    ) -> anyhow::Result<(Vec<CloudPatchRecord>, bool)> {
        let page_size = limit.clamp(1, 200);
        let _lock = Self::acquire_shared_lock(&self.dir)?;
        LocalDb::load_patches_page_fast(&self.dir, cursor, page_size)
    }

    pub fn save_patch(&self, mut patch: CloudPatchRecord) -> anyhow::Result<()> {
        patch.author_id = LOCAL_USER_ID.to_string();
        LocalDb::insert_patch(&self.dir, patch)
    }

    pub fn read_patch_body(&self, patch_id: &str) -> anyhow::Result<String> {
        let _lock = Self::acquire_shared_lock(&self.dir)?;
        LocalDb::read_patch_body(&self.dir, patch_id)
    }

    pub fn delete_patch(&self, patch_id: &str) -> anyhow::Result<()> {
        LocalDb::delete_patch(&self.dir, patch_id)
    }

    /// Acquires a shared lock on `offline_db.lock` if `dir` exists, preventing concurrent Windows
    /// readers and writers from colliding on atomic `fs::rename` operations.
    fn acquire_shared_lock(dir: &Path) -> anyhow::Result<Option<File>> {
        if !dir.exists() {
            return Ok(None);
        }
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("offline_db.lock"))?;
        lock.lock_shared()?;
        Ok(Some(lock))
    }
}

impl LocalDb {
    fn validate_patch_id(patch_id: &str) -> anyhow::Result<()> {
        ensure!(
            !patch_id.is_empty()
                && !patch_id.contains("..")
                && !patch_id.contains('/')
                && !patch_id.contains('\\')
                && !patch_id.contains('\0'),
            "Invalid local patch ID"
        );
        Ok(())
    }

    fn is_windows_reserved_stem(s: &str) -> bool {
        matches!(
            s,
            "con"
                | "prn"
                | "aux"
                | "nul"
                | "com1"
                | "com2"
                | "com3"
                | "com4"
                | "com5"
                | "com6"
                | "com7"
                | "com8"
                | "com9"
                | "lpt1"
                | "lpt2"
                | "lpt3"
                | "lpt4"
                | "lpt5"
                | "lpt6"
                | "lpt7"
                | "lpt8"
                | "lpt9"
        )
    }

    fn sidecar_filename(patch_id: &str) -> anyhow::Result<String> {
        Self::validate_patch_id(patch_id)?;
        // Keep canonical lowercase ASCII IDs (such as UUIDs) human-readable and collision-free
        // even on case-insensitive filesystems; hash any uppercase, non-ASCII/special-char,
        // `h_`-prefixed (reserved for SHA-256 hashes), or Windows reserved device name IDs.
        if patch_id.len() <= 128
            && !patch_id.starts_with("h_")
            && !Self::is_windows_reserved_stem(patch_id)
            && patch_id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_'))
        {
            Ok(format!("{patch_id}.patch"))
        } else {
            let digest = Sha256::digest(patch_id.as_bytes());
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            Ok(format!("h_{hex}.patch"))
        }
    }

    /// Backwards-compatible sidecar filename for mixed-case ASCII IDs written by earlier builds.
    fn legacy_sidecar_filename(patch_id: &str) -> Option<String> {
        if !patch_id.is_empty()
            && patch_id.len() <= 128
            && patch_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            && patch_id.bytes().any(|b| b.is_ascii_uppercase())
        {
            Some(format!("{patch_id}.patch"))
        } else {
            None
        }
    }

    /// O(1) exact-case on-disk filename lookup without `read_dir()`:
    /// returns `Some(actual_on_disk_name)` if an entry resolves at `dir.join(candidate)` (using
    /// OS canonicalization on Windows/macOS to recover the true on-disk casing), or `None` if absent.
    fn exact_on_disk_filename(dir: &Path, candidate: &str) -> Option<String> {
        let path = dir.join(candidate);
        if !path.is_file() {
            return None;
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            let canon = fs::canonicalize(&path).ok()?;
            Some(canon.file_name()?.to_string_lossy().into_owned())
        }
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            Some(candidate.to_string())
        }
    }

    fn exact_file_exists_on_disk(dir: &Path, expected_name: &str) -> bool {
        Self::exact_on_disk_filename(dir, expected_name).as_deref() == Some(expected_name)
    }

    /// Renames `from` -> `to` with bounded Windows retries for transient AV/indexer sharing locks.
    fn rename_with_retry(from: &Path, to: &Path) -> std::io::Result<()> {
        for attempt in 0..8 {
            match fs::rename(from, to) {
                Ok(()) => return Ok(()),
                Err(e)
                    if cfg!(target_os = "windows")
                        && (e.kind() == std::io::ErrorKind::PermissionDenied
                            || matches!(e.raw_os_error(), Some(5) | Some(32) | Some(33)))
                        && attempt + 1 < 8 =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!("rename_with_retry returns on final attempt")
    }

    /// Before writing `canonical_name` (e.g. `abc.patch`), checks in O(1) whether a differently-cased
    /// legacy sidecar (e.g. `ABC.patch`) already occupies the same case-insensitive slot on disk.
    /// If so, atomically migrates `ABC.patch` to its collision-free hashed filename
    /// (`h_<sha256("ABC")>.patch`) first so writing `abc.patch` on Windows/macOS never destroys
    /// the legacy patch's body.
    ///
    /// If `h_<sha256("ABC")>.patch` already exists on disk but is corrupted/unreadable while
    /// `ABC.patch` is valid, rescues `ABC.patch` over the corrupt file instead of discarding
    /// the valid legacy backup.
    fn migrate_colliding_legacy_sidecar(
        patches_dir: &Path,
        canonical_name: &str,
        rollback: &mut Vec<RollbackOp>,
        post_commit_cleanup: &mut VecDeque<PathBuf>,
    ) -> anyhow::Result<()> {
        let Some(old_name) = Self::exact_on_disk_filename(patches_dir, canonical_name)
            .filter(|actual| actual != canonical_name)
        else {
            return Ok(());
        };
        let Some(legacy_id) = old_name.strip_suffix(".patch") else {
            return Ok(());
        };
        let migrated_name = Self::sidecar_filename(legacy_id)?;
        let old_path = patches_dir.join(&old_name);
        let new_path = patches_dir.join(&migrated_name);
        if migrated_name == old_name {
            return Ok(());
        }
        let new_content = fs::read_to_string(&new_path).ok();
        let old_content = fs::read_to_string(&old_path).ok();
        let new_valid_for_old = match (new_content.as_deref(), old_content.as_deref()) {
            (Some(nc), Some(oc)) => sidecar_is_valid_against(nc, oc),
            (Some(nc), None) => is_valid_patch_body(nc),
            (None, _) => false,
        };
        let old_is_valid = old_content.as_deref().is_some_and(is_valid_patch_body);
        if !Self::exact_file_exists_on_disk(patches_dir, &migrated_name) {
            Self::rename_with_retry(&old_path, &new_path)?;
            rollback.push(RollbackOp::RestoreRename {
                orig: old_path,
                moved: new_path,
            });
        } else if !new_valid_for_old && old_is_valid {
            // Canonical hashed copy is corrupt/truncated while the legacy file is valid:
            // preserve the corrupt file in a rollback backup and promote the valid legacy backup.
            let bak = patches_dir.join(format!(".bak-{}.tmp", rand::random::<u64>()));
            Self::rename_with_retry(&new_path, &bak)?;
            rollback.push(RollbackOp::RestoreRename {
                orig: new_path.clone(),
                moved: bak.clone(),
            });
            Self::rename_with_retry(&old_path, &new_path)?;
            rollback.push(RollbackOp::RestoreRename {
                orig: old_path,
                moved: new_path,
            });
            post_commit_cleanup.push_back(bak);
        } else {
            // Canonical hashed copy is already valid (or both are unreadable); stage away the
            // stale legacy duplicate so creating `canonical_name` gets exact lowercase casing.
            let staged = patches_dir.join(format!(".mig-{}.tmp", rand::random::<u64>()));
            Self::rename_with_retry(&old_path, &staged)?;
            rollback.push(RollbackOp::RestoreRename {
                orig: old_path,
                moved: staged.clone(),
            });
            post_commit_cleanup.push_back(staged);
        }
        Ok(())
    }

    fn write_patch_body_exact(
        patches_dir: &Path,
        canonical_name: &str,
        content: &str,
    ) -> anyhow::Result<PathBuf> {
        fs::create_dir_all(patches_dir)?;
        let target = patches_dir.join(canonical_name);
        let tmp = patches_dir.join(format!(".patch-{}.tmp", rand::random::<u64>()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> anyhow::Result<()> {
            let mut f = options.open(&tmp)?;
            f.write_all(content.as_bytes())?;
            f.sync_all()?;
            drop(f);
            Self::rename_with_retry(&tmp, &target)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        result.map(|()| target)
    }

    fn load_file(path: &Path) -> anyhow::Result<Option<Self>> {
        match fs::read(path) {
            Ok(bytes) => {
                let mut db: Self = serde_json::from_slice(&bytes)?;
                db.workspaces.retain(|ws| ws.user_id == LOCAL_USER_ID);
                db.cloud_patches.retain(|patch| patch.author_id == LOCAL_USER_ID);
                Ok(Some(db))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Reads a single local patch body directly from its sidecar file in O(1) without parsing
    /// `offline_db.json` or enumerating `offline_patches/`, verifying exact case-sensitive
    /// filenames so `abc` can never accidentally read `ABC.patch` on Windows/macOS.
    fn read_patch_body(dir: &Path, patch_id: &str) -> anyhow::Result<String> {
        let canonical_name = Self::sidecar_filename(patch_id)?;
        let patches_dir = dir.join("offline_patches");

        let mut unstructured_fallback: Option<String> = None;

        if Self::exact_file_exists_on_disk(&patches_dir, &canonical_name) {
            let target = patches_dir.join(&canonical_name);
            match fs::read_to_string(&target) {
                Ok(content) if looks_like_structured_patch(&content) => return Ok(content),
                Ok(content) if is_valid_patch_body(&content) => {
                    unstructured_fallback = Some(content);
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidData
                    ) => {}
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && Self::exact_file_exists_on_disk(&patches_dir, &legacy_name)
        {
            let legacy_target = patches_dir.join(legacy_name);
            if let Ok(content) = fs::read_to_string(&legacy_target) {
                if looks_like_structured_patch(&content) {
                    return Ok(content);
                }
                if unstructured_fallback.is_none() && is_valid_patch_body(&content) {
                    unstructured_fallback = Some(content);
                }
            }
        }
        // Backwards-compatible fallback for legacy inline JSON rows (also rescues a valid
        // structured patch backup when the on-disk sidecar contains UTF-8 garbage/truncation).
        let db_opt = Self::load(dir).ok();
        let row_opt = db_opt
            .as_ref()
            .and_then(|db| db.cloud_patches.iter().find(|p| p.id == patch_id));
        if let Some(row) = row_opt {
            if looks_like_structured_patch(&row.patch_content) {
                return Ok(row.patch_content.clone());
            }
            if unstructured_fallback.is_none() && is_valid_patch_body(&row.patch_content) {
                unstructured_fallback = Some(row.patch_content.clone());
            }
        }
        // If the active DB (`offline_db.json`) still has the metadata row for `patch_id` but its
        // sidecar was lost or corrupted, read the body from the untouched legacy `local_db.json`
        // backup if present. Never fall back to `local_db.json` when the active DB loaded cleanly
        // and `patch_id` is absent (e.g. after `delete_patch`), so deleted patches never reappear.
        if row_opt.is_some()
            && let Ok(Some(legacy_db)) = Self::load_file(&dir.join("local_db.json"))
            && let Some(legacy_row) = legacy_db
                .cloud_patches
                .into_iter()
                .find(|p| p.id == patch_id && is_valid_patch_body(&p.patch_content))
        {
            if looks_like_structured_patch(&legacy_row.patch_content) {
                return Ok(legacy_row.patch_content);
            }
            if unstructured_fallback.is_none() {
                unstructured_fallback = Some(legacy_row.patch_content);
            }
        }
        if let Some(fallback) = unstructured_fallback {
            return Ok(fallback);
        }
        if db_opt.is_none() {
            // Propagate corrupt DB parse errors if no valid sidecar satisfied the read.
            Self::load(dir)?;
        }
        if row_opt.is_none() {
            return Err(anyhow!("Patch not found locally"));
        }
        Err(anyhow!("Saved patch content is missing for '{patch_id}'"))
    }

    /// Stages all existing sidecars belonging strictly to `patch_id` by renaming them to
    /// temporary `.del-*.tmp` paths BEFORE committing `offline_db.json`. Uses O(1) exact-case
    /// on-disk filename checks (zero `read_dir`) so deleting `ABC` can never delete `abc.patch`,
    /// while cleanly removing `ABC.patch` instead of leaving an orphan that could later be
    /// migrated when saving `abc`.
    fn stage_delete_patch_sidecars(dir: &Path, patch_id: &str) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
        let patches_dir = dir.join("offline_patches");
        let mut candidates = Vec::with_capacity(2);
        if let Ok(canonical_name) = Self::sidecar_filename(patch_id)
            && Self::exact_file_exists_on_disk(&patches_dir, &canonical_name)
        {
            candidates.push(patches_dir.join(canonical_name));
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && Self::exact_file_exists_on_disk(&patches_dir, &legacy_name)
        {
            candidates.push(patches_dir.join(legacy_name));
        }
        let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
        for orig in candidates {
            let parent = orig.parent().expect("patch parent dir");
            let temp = parent.join(format!(".del-{}.tmp", rand::random::<u64>()));
            match Self::rename_with_retry(&orig, &temp) {
                Ok(()) => staged.push((orig, temp)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    for (prev_orig, prev_temp) in staged {
                        let _ = Self::rename_with_retry(&prev_temp, &prev_orig);
                    }
                    return Err(e.into());
                }
            }
        }
        Ok(staged)
    }

    fn has_readable_nonempty_sidecar_for_patch(
        patches_dir: &Path,
        patch_id: &str,
        canonical_name: &str,
        reference_backup: Option<&str>,
    ) -> bool {
        let check_file = |path: PathBuf| -> bool {
            let Ok(content) = fs::read_to_string(path) else {
                return false;
            };
            match reference_backup {
                Some(ref_body) => sidecar_is_valid_against(&content, ref_body),
                None => is_valid_patch_body(&content),
            }
        };
        if Self::exact_file_exists_on_disk(patches_dir, canonical_name)
            && check_file(patches_dir.join(canonical_name))
        {
            return true;
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && Self::exact_file_exists_on_disk(patches_dir, &legacy_name)
            && check_file(patches_dir.join(&legacy_name))
        {
            return true;
        }
        false
    }

    fn insert_patch(dir: &Path, patch: CloudPatchRecord) -> anyhow::Result<()> {
        Self::validate_patch_id(&patch.id)?;
        ensure!(
            is_valid_patch_body(&patch.patch_content),
            "Saved patch content is empty or corrupted"
        );
        let upsert_id = patch.id.clone();
        Self::update_inner(dir, Some(&upsert_id), None, |db| {
            db.cloud_patches.retain(|existing| existing.id != patch.id);
            db.cloud_patches.insert(0, patch);
        })
    }

    fn delete_patch(dir: &Path, patch_id: &str) -> anyhow::Result<()> {
        Self::validate_patch_id(patch_id)?;
        Self::update_inner(dir, None, Some(patch_id), |db| {
            db.cloud_patches.retain(|p| p.id != patch_id);
        })
    }

    fn active_db_path(dir: &Path) -> Option<PathBuf> {
        for name in ["offline_db.json", "local_db.json"] {
            let candidate = dir.join(name);
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    fn write_db_ndjson(file: &mut BufWriter<File>, db: &LocalDb) -> anyhow::Result<()> {
        // Emit 100% valid JSON with each sorted patch object on its own newline-delimited line so
        // `list_patches_after` can binary-search directly to any cursor (first, middle, or last page)
        // in O(log FileSize) without reading or parsing the rest of the file.
        file.write_all(b"{\"patches_sorted\":true,\"patches_ndjson\":true,\"workspaces\":")?;
        serde_json::to_writer(&mut *file, &db.workspaces)?;
        file.write_all(b",\"cloud_patches\":[\n")?;
        for (idx, patch) in db.cloud_patches.iter().enumerate() {
            serde_json::to_writer(&mut *file, patch)?;
            if idx + 1 < db.cloud_patches.len() {
                file.write_all(b",\n")?;
            } else {
                file.write_all(b"\n")?;
            }
        }
        file.write_all(b"]}")?;
        Ok(())
    }

    fn parse_ndjson_patch_line(line: &str) -> Option<CloudPatchRecord> {
        let trimmed = line.trim_end_matches(['\r', '\n']).trim_end_matches(',');
        if trimmed.is_empty() || trimmed == "]}" {
            return None;
        }
        serde_json::from_str::<CloudPatchRecord>(trimmed).ok()
    }

    /// O(log FileSize) byte-offset binary search for NDJSON-formatted sorted `offline_db.json`.
    /// Returns `Ok(Some((rows, has_more)))` when the file matches the exact sorted NDJSON layout,
    /// or `Ok(None)` to fall back cleanly to full-file parsing for legacy/external files.
    fn try_load_patches_page_ndjson_bsearch(
        path: &Path,
        cursor: Option<&PatchPageCursor>,
        page_size: usize,
    ) -> anyhow::Result<Option<(Vec<CloudPatchRecord>, bool)>> {
        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Some((Vec::new(), false))),
            Err(e) => return Err(e.into()),
        };
        let file_len = file.metadata()?.len();
        if file_len < 32 {
            return Ok(None);
        }

        // Verify EOF tail ends with `\n]}` so we know `array_end = file_len - 2`.
        let mut tail = [0u8; 3];
        file.seek(SeekFrom::Start(file_len - 3))?;
        file.read_exact(&mut tail)?;
        if &tail != b"\n]}" {
            return Ok(None);
        }
        let array_end = file_len - 2;

        file.seek(SeekFrom::Start(0))?;
        let mut reader = BufReader::with_capacity(64 * 1024, file);
        let mut raw_buf: Vec<u8> = Vec::with_capacity(1024);
        let header_bytes = reader.read_until(b'\n', &mut raw_buf)? as u64;
        let Ok(header) = std::str::from_utf8(&raw_buf) else {
            return Ok(None);
        };
        if !header.starts_with("{\"patches_sorted\":true,\"patches_ndjson\":true,")
            || !header.ends_with("\"cloud_patches\":[\n")
        {
            return Ok(None);
        }
        let array_start = header_bytes;
        if array_start >= array_end {
            return Ok(Some((Vec::new(), false)));
        }

        let mut lo = array_start;
        if let Some(c) = cursor {
            let mut hi = array_end;
            // Invariant: `lo` is always line-aligned and every record strictly before `lo` is `>= cursor`.
            while hi.saturating_sub(lo) > 32 * 1024 {
                let mid = lo + (hi - lo) / 2;
                reader.seek(SeekFrom::Start(mid))?;
                // Advance to the next raw `0x0A` newline byte WITHOUT decoding UTF-8, because
                // `mid` can land inside a multi-byte UTF-8 character (e.g. Korean/CJK/emoji).
                raw_buf.clear();
                let skipped = reader.read_until(b'\n', &mut raw_buf)? as u64;
                let line_pos = mid + skipped;
                if skipped == 0 || line_pos >= hi {
                    break;
                }
                raw_buf.clear();
                let read = reader.read_until(b'\n', &mut raw_buf)? as u64;
                if read == 0 {
                    return Ok(None);
                }
                let Ok(line_str) = std::str::from_utf8(&raw_buf) else {
                    return Ok(None);
                };
                if line_str.trim() == "]}" {
                    hi = mid;
                    continue;
                }
                let Some(rec) = Self::parse_ndjson_patch_line(line_str) else {
                    return Ok(None);
                };
                if rec.author_id != LOCAL_USER_ID {
                    return Ok(None);
                }
                if !key_after_cursor(rec.created_at, &rec.id, Some(c)) {
                    lo = line_pos + read;
                } else {
                    hi = mid;
                }
            }
        }

        reader.seek(SeekFrom::Start(lo))?;
        let target = page_size + 1;
        let mut collected = Vec::with_capacity(target);
        let mut prev_key: Option<(i64, String)> = None;
        loop {
            raw_buf.clear();
            let n = reader.read_until(b'\n', &mut raw_buf)?;
            if n == 0 {
                break;
            }
            let Ok(line_str) = std::str::from_utf8(&raw_buf) else {
                return Ok(None);
            };
            if line_str.trim() == "]}" {
                break;
            }
            let Some(mut rec) = Self::parse_ndjson_patch_line(line_str) else {
                return Ok(None);
            };
            if let Some((prev_ts, ref prev_id)) = prev_key
                && (rec.created_at > prev_ts
                    || (rec.created_at == prev_ts && rec.id.as_str() > prev_id.as_str()))
            {
                return Ok(None);
            }
            prev_key = Some((rec.created_at, rec.id.clone()));
            if rec.author_id != LOCAL_USER_ID {
                continue;
            }
            if key_after_cursor(rec.created_at, &rec.id, cursor) {
                rec.patch_content.clear();
                collected.push(rec);
                if collected.len() >= target {
                    break;
                }
            }
        }

        let has_more = collected.len() > page_size;
        collected.truncate(page_size);
        Ok(Some((collected, has_more)))
    }

    fn load_patches_page_fast(
        dir: &Path,
        cursor: Option<&PatchPageCursor>,
        page_size: usize,
    ) -> anyhow::Result<(Vec<CloudPatchRecord>, bool)> {
        let Some(path) = Self::active_db_path(dir) else {
            return Ok((Vec::new(), false));
        };

        // 1. O(log FileSize) binary search on newline-delimited sorted JSON (sub-ms for first,
        //    middle, AND last page of 50,000+ patches).
        if let Some(res) = Self::try_load_patches_page_ndjson_bsearch(&path, cursor, page_size)? {
            return Ok(res);
        }

        // 2. For compact sorted files without NDJSON newlines: stream early-stop on page 1 only
        //    (deep cursors skip straight to the much faster zero-copy `from_slice` pass below).
        if cursor.is_none() {
            let file = match File::open(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((Vec::new(), false)),
                Err(e) => return Err(e.into()),
            };
            let mut reader = BufReader::with_capacity(64 * 1024, file);
            let mut state = StreamSortedState {
                cursor,
                target: page_size + 1,
                sorted_hint: false,
                fallback_needed: false,
                collected: Vec::with_capacity(page_size + 1),
            };
            let mut de = serde_json::Deserializer::from_reader(&mut reader);
            match StreamSortedSeed(&mut state).deserialize(&mut de) {
                Ok(()) if !state.fallback_needed => {
                    let has_more = state.collected.len() > page_size;
                    state.collected.truncate(page_size);
                    return Ok((state.collected, has_more));
                }
                Err(_) if state.collected.len() > page_size && !state.fallback_needed => {
                    state.collected.truncate(page_size);
                    return Ok((state.collected, true));
                }
                Ok(()) => {}
                Err(_) if state.fallback_needed => {}
                Err(e) => return Err(e.into()),
            }
        }

        // 3. Unsorted / legacy / non-NDJSON deep-cursor fallback: single zero-copy pass over raw
        //    bytes using `Cow<'de, str>` and a bounded min-heap of size `page_size + 1`.
        let bytes = fs::read(&path)?;
        let mut heap: BinaryHeap<Reverse<HeapPatch<'_>>> = BinaryHeap::with_capacity(page_size + 2);
        let mut de = serde_json::Deserializer::from_slice(&bytes);
        UnsortedTopKSeed {
            cursor,
            limit: page_size + 1,
            heap: &mut heap,
        }
        .deserialize(&mut de)?;

        let mut winners: Vec<BorrowedPatch<'_>> = heap.into_iter().map(|Reverse(h)| h.patch).collect();
        winners.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| b.id.as_ref().cmp(a.id.as_ref()))
        });
        let has_more = winners.len() > page_size;
        let rows = winners
            .into_iter()
            .take(page_size)
            .map(BorrowedPatch::into_owned_metadata)
            .collect();
        Ok((rows, has_more))
    }

    fn load(dir: &Path) -> anyhow::Result<Self> {
        // Legacy caches mixed local data with older records. Import local rows only, leaving
        // `local_db.json` intact for manual recovery if `offline_db.json` does not exist yet.
        for name in ["offline_db.json", "local_db.json"] {
            if let Some(db) = Self::load_file(&dir.join(name))? {
                return Ok(db);
            }
        }
        Ok(Self::default())
    }

    fn update(dir: &Path, change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        Self::update_inner(dir, None, None, change)
    }

    fn update_inner(
        dir: &Path,
        upsert_patch_id: Option<&str>,
        deleted_patch_id: Option<&str>,
        change: impl FnOnce(&mut Self),
    ) -> anyhow::Result<()> {
        fs::create_dir_all(dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join("offline_db.lock"))?;
        lock.lock()?;
        // Load BEFORE writing any sidecar so a corrupt `offline_db.json` never leaves orphan files.
        let mut db = Self::load(dir)?;
        change(&mut db);

        let patches_dir = dir.join("offline_patches");
        let mut rollback_ops: Vec<RollbackOp> = Vec::new();
        let mut post_commit_cleanup: VecDeque<PathBuf> = VecDeque::new();

        let run_rollback = |ops: Vec<RollbackOp>| {
            for op in ops.into_iter().rev() {
                match op {
                    RollbackOp::RemoveCreated(path) => {
                        let _ = fs::remove_file(path);
                    }
                    RollbackOp::RestoreRename { orig, moved } => {
                        let _ = Self::rename_with_retry(&moved, &orig);
                    }
                }
            }
        };

        for p in &mut db.cloud_patches {
            if !p.patch_content.is_empty() {
                let canonical_name = Self::sidecar_filename(&p.id)?;
                let is_explicit_upsert = upsert_patch_id == Some(p.id.as_str());
                if !is_valid_patch_body(&p.patch_content) {
                    if is_explicit_upsert {
                        run_rollback(rollback_ops);
                        return Err(anyhow!("Saved patch content is empty or corrupted"));
                    }
                    // Never overwrite a valid sidecar (or write corrupt inline data onto disk).
                    if Self::has_readable_nonempty_sidecar_for_patch(
                        &patches_dir,
                        &p.id,
                        &canonical_name,
                        None,
                    ) {
                        p.patch_content.clear();
                    }
                    continue;
                }
                // Never overwrite a valid readable sidecar on disk with stale inline backup
                // content restored from `local_db.json` or an older `offline_db.json` backup.
                // However, if the existing sidecar on disk is corrupt/unreadable/NUL-damaged/
                // broken-Base64/truncated compared to the valid inline backup, DO repair it
                // instead of discarding the backup!
                if !is_explicit_upsert
                    && Self::has_readable_nonempty_sidecar_for_patch(
                        &patches_dir,
                        &p.id,
                        &canonical_name,
                        Some(&p.patch_content),
                    )
                {
                    p.patch_content.clear();
                    continue;
                }
                if let Err(e) = Self::migrate_colliding_legacy_sidecar(
                    &patches_dir,
                    &canonical_name,
                    &mut rollback_ops,
                    &mut post_commit_cleanup,
                ) {
                    run_rollback(rollback_ops);
                    return Err(e);
                }
                // Also retire any legacy mixed-case sidecar for THIS patch ID (e.g. `MyPatch.patch`
                // alongside new `h_<sha256>.patch`) so `read_patch_body` can never fall back to a
                // stale legacy body after an upsert.
                if let Some(legacy_name) = Self::legacy_sidecar_filename(&p.id)
                    && legacy_name != canonical_name
                    && Self::exact_file_exists_on_disk(&patches_dir, &legacy_name)
                {
                    let legacy_path = patches_dir.join(&legacy_name);
                    let staged = patches_dir.join(format!(".mig-{}.tmp", rand::random::<u64>()));
                    if let Err(e) = Self::rename_with_retry(&legacy_path, &staged) {
                        run_rollback(rollback_ops);
                        return Err(e.into());
                    }
                    rollback_ops.push(RollbackOp::RestoreRename {
                        orig: legacy_path,
                        moved: staged.clone(),
                    });
                    post_commit_cleanup.push_back(staged);
                }
                let existed = Self::exact_file_exists_on_disk(&patches_dir, &canonical_name);
                if existed {
                    let target = patches_dir.join(&canonical_name);
                    let bak = patches_dir.join(format!(".bak-{}.tmp", rand::random::<u64>()));
                    if let Err(e) = fs::copy(&target, &bak) {
                        let _ = fs::remove_file(&bak);
                        run_rollback(rollback_ops);
                        return Err(e.into());
                    }
                    rollback_ops.push(RollbackOp::RestoreRename {
                        orig: target,
                        moved: bak.clone(),
                    });
                    post_commit_cleanup.push_back(bak);
                }
                match Self::write_patch_body_exact(&patches_dir, &canonical_name, &p.patch_content) {
                    Ok(written) => {
                        if !existed {
                            rollback_ops.push(RollbackOp::RemoveCreated(written));
                        }
                        p.patch_content.clear();
                    }
                    Err(e) => {
                        run_rollback(rollback_ops);
                        return Err(e);
                    }
                }
            }
        }

        // Keep `cloud_patches` sorted `(created_at DESC, id DESC)` on disk so `list_patches_after`
        // can stream from byte 0 and stop after `page_size + 1` records.
        db.cloud_patches
            .sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        db.patches_sorted = true;

        // Stage deletion of the target sidecar(s) BEFORE committing `offline_db.json` so a
        // locked sidecar on Windows aborts cleanly without leaving metadata and disk out of sync.
        let staged_deletes = if let Some(del_id) = deleted_patch_id {
            match Self::stage_delete_patch_sidecars(dir, del_id) {
                Ok(staged) => staged,
                Err(e) => {
                    run_rollback(rollback_ops);
                    return Err(e);
                }
            }
        } else {
            Vec::new()
        };

        let tmp = dir.join(format!(".offline_db-{}.tmp", rand::random::<u64>()));
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let result = (|| -> anyhow::Result<()> {
            let mut file = BufWriter::new(options.open(&tmp)?);
            Self::write_db_ndjson(&mut file, &db)?;
            file.flush()?;
            file.get_ref().sync_all()?;
            drop(file);
            let target = dir.join("offline_db.json");
            Self::rename_with_retry(&tmp, &target)?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            for (orig, temp) in staged_deletes {
                let _ = Self::rename_with_retry(&temp, &orig);
            }
            run_rollback(rollback_ops);
            return Err(e);
        }

        for (_orig, temp) in staged_deletes {
            let _ = fs::remove_file(temp);
        }
        for stale in post_commit_cleanup {
            let _ = fs::remove_file(stale);
        }
        Ok(())
    }
}

const STREAM_EARLY_STOP: &str = "__hedgehog_stream_early_stop__";
const STREAM_FALLBACK: &str = "__hedgehog_stream_fallback__";

fn key_after_cursor(created_at: i64, id: &str, cursor: Option<&PatchPageCursor>) -> bool {
    match cursor {
        Some(c) => created_at < c.created_at || (created_at == c.created_at && id < c.id.as_str()),
        None => true,
    }
}

struct StreamSortedState<'a> {
    cursor: Option<&'a PatchPageCursor>,
    target: usize,
    sorted_hint: bool,
    fallback_needed: bool,
    collected: Vec<CloudPatchRecord>,
}

struct StreamSortedSeed<'a, 'b>(&'b mut StreamSortedState<'a>);

impl<'de> DeserializeSeed<'de> for StreamSortedSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for StreamSortedSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a local database JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "patches_sorted" => {
                    self.0.sorted_hint = map.next_value::<bool>()?;
                }
                "cloud_patches" => {
                    if !self.0.sorted_hint {
                        self.0.fallback_needed = true;
                        return Err(de::Error::custom(STREAM_FALLBACK));
                    }
                    map.next_value_seed(SortedPatchSeqSeed(self.0))?;
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

struct SortedPatchSeqSeed<'a, 'b>(&'b mut StreamSortedState<'a>);

impl<'de> DeserializeSeed<'de> for SortedPatchSeqSeed<'_, '_> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for SortedPatchSeqSeed<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a sorted sequence of patch records")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut prev_key: Option<(i64, String)> = None;
        while let Some(outcome) = seq.next_element_seed(StreamingPatchRowSeed(self.0.cursor))? {
            let (ts, id, record_opt) = outcome;
            if let Some((prev_ts, ref prev_id)) = prev_key
                && (ts > prev_ts || (ts == prev_ts && id.as_str() > prev_id.as_str()))
            {
                self.0.fallback_needed = true;
                return Err(de::Error::custom(STREAM_FALLBACK));
            }
            prev_key = Some((ts, id));
            if let Some(mut rec) = record_opt {
                rec.patch_content.clear();
                self.0.collected.push(rec);
                if self.0.collected.len() >= self.0.target {
                    return Err(de::Error::custom(STREAM_EARLY_STOP));
                }
            }
        }
        Ok(())
    }
}

/// Streams a single patch object from a sorted `cloud_patches` array.
/// When `created_at` (emitted first) is already strictly above `cursor.created_at`,
/// remaining string fields are skipped with `IgnoredAny` (zero heap allocations).
struct StreamingPatchRowSeed<'a>(Option<&'a PatchPageCursor>);

impl<'de> DeserializeSeed<'de> for StreamingPatchRowSeed<'_> {
    type Value = (i64, String, Option<CloudPatchRecord>);

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for StreamingPatchRowSeed<'_> {
    type Value = (i64, String, Option<CloudPatchRecord>);

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a saved patch object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut created_at: Option<i64> = None;
        let mut id: Option<String> = None;
        let mut author_id: Option<String> = None;
        let mut share_code = String::new();
        let mut title = String::new();
        let mut description = String::new();
        let mut repo_name = String::new();
        let mut base_branch = String::new();
        let mut author_email = String::new();
        let mut skip_payload = false;

        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            match key.as_ref() {
                "created_at" => {
                    let ts = map.next_value::<i64>()?;
                    created_at = Some(ts);
                    if let Some(c) = self.0
                        && ts > c.created_at
                    {
                        skip_payload = true;
                    }
                }
                "id" => {
                    let val = map.next_value::<String>()?;
                    if let Some(c) = self.0
                        && created_at == Some(c.created_at)
                        && val.as_str() >= c.id.as_str()
                    {
                        skip_payload = true;
                    }
                    id = Some(val);
                }
                "author_id" => {
                    let val = map.next_value::<String>()?;
                    if val != LOCAL_USER_ID {
                        skip_payload = true;
                    }
                    author_id = Some(val);
                }
                _ if skip_payload => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
                "share_code" => share_code = map.next_value()?,
                "title" => title = map.next_value()?,
                "description" => description = map.next_value()?,
                "repo_name" => repo_name = map.next_value()?,
                "base_branch" => base_branch = map.next_value()?,
                "author_email" => author_email = map.next_value()?,
                "patch_content" => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
                _ => {
                    let _ = map.next_value::<IgnoredAny>()?;
                }
            }
        }

        let ts = created_at.ok_or_else(|| de::Error::missing_field("created_at"))?;
        let id_str = id.ok_or_else(|| de::Error::missing_field("id"))?;
        let author = author_id.unwrap_or_else(default_local_user_id);
        let matches = !skip_payload && author == LOCAL_USER_ID && key_after_cursor(ts, &id_str, self.0);
        let record = matches.then(|| CloudPatchRecord {
            created_at: ts,
            id: id_str.clone(),
            author_id: author,
            share_code,
            title,
            description,
            repo_name,
            base_branch,
            author_email,
            patch_content: String::new(),
        });
        Ok((ts, id_str, record))
    }
}

/// Zero-copy borrowed patch record for unsorted/legacy JSON fallback scans.
#[derive(Deserialize)]
struct BorrowedPatch<'a> {
    created_at: i64,
    #[serde(borrow)]
    id: Cow<'a, str>,
    #[serde(default = "default_local_user_cow", borrow)]
    author_id: Cow<'a, str>,
    #[serde(borrow)]
    share_code: Cow<'a, str>,
    #[serde(borrow)]
    title: Cow<'a, str>,
    #[serde(borrow)]
    description: Cow<'a, str>,
    #[serde(borrow)]
    repo_name: Cow<'a, str>,
    #[serde(borrow)]
    base_branch: Cow<'a, str>,
    #[serde(default, borrow)]
    author_email: Cow<'a, str>,
    #[serde(default)]
    patch_content: IgnoredAny,
}

fn default_local_user_cow() -> Cow<'static, str> {
    Cow::Borrowed(LOCAL_USER_ID)
}

impl BorrowedPatch<'_> {
    fn into_owned_metadata(self) -> CloudPatchRecord {
        let _ = self.patch_content;
        CloudPatchRecord {
            created_at: self.created_at,
            id: self.id.into_owned(),
            author_id: self.author_id.into_owned(),
            share_code: self.share_code.into_owned(),
            title: self.title.into_owned(),
            description: self.description.into_owned(),
            repo_name: self.repo_name.into_owned(),
            base_branch: self.base_branch.into_owned(),
            author_email: self.author_email.into_owned(),
            patch_content: String::new(),
        }
    }
}

struct HeapPatch<'a> {
    patch: BorrowedPatch<'a>,
}

impl Eq for HeapPatch<'_> {}

impl PartialEq for HeapPatch<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.patch.created_at == other.patch.created_at && self.patch.id == other.patch.id
    }
}

impl Ord for HeapPatch<'_> {
    fn cmp(&self, other: &Self) -> Ordering {
        self.patch
            .created_at
            .cmp(&other.patch.created_at)
            .then_with(|| self.patch.id.as_ref().cmp(other.patch.id.as_ref()))
    }
}

impl PartialOrd for HeapPatch<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

struct UnsortedTopKSeed<'a, 'b, 'de> {
    cursor: Option<&'a PatchPageCursor>,
    limit: usize,
    heap: &'b mut BinaryHeap<Reverse<HeapPatch<'de>>>,
}

impl<'de> DeserializeSeed<'de> for UnsortedTopKSeed<'_, '_, 'de> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for UnsortedTopKSeed<'_, '_, 'de> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a local database JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(key) = map.next_key::<Cow<'de, str>>()? {
            if key.as_ref() == "cloud_patches" {
                map.next_value_seed(UnsortedPatchSeqSeed {
                    cursor: self.cursor,
                    limit: self.limit,
                    heap: self.heap,
                })?;
            } else {
                let _ = map.next_value::<IgnoredAny>()?;
            }
        }
        Ok(())
    }
}

struct UnsortedPatchSeqSeed<'a, 'b, 'de> {
    cursor: Option<&'a PatchPageCursor>,
    limit: usize,
    heap: &'b mut BinaryHeap<Reverse<HeapPatch<'de>>>,
}

impl<'de> DeserializeSeed<'de> for UnsortedPatchSeqSeed<'_, '_, 'de> {
    type Value = ();

    fn deserialize<D: serde::Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_seq(self)
    }
}

impl<'de> Visitor<'de> for UnsortedPatchSeqSeed<'_, '_, 'de> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a sequence of saved patches")
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        while let Some(patch) = seq.next_element::<BorrowedPatch<'de>>()? {
            if patch.author_id.as_ref() != LOCAL_USER_ID
                || !key_after_cursor(patch.created_at, patch.id.as_ref(), self.cursor)
            {
                continue;
            }
            if self.heap.len() < self.limit {
                self.heap.push(Reverse(HeapPatch { patch }));
            } else if let Some(mut min_slot) = self.heap.peek_mut() {
                let ord = patch
                    .created_at
                    .cmp(&min_slot.0.patch.created_at)
                    .then_with(|| patch.id.as_ref().cmp(min_slot.0.patch.id.as_ref()));
                if ord == Ordering::Greater {
                    *min_slot = Reverse(HeapPatch { patch });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_patch(id: &str, content: &str, created_at: i64) -> CloudPatchRecord {
        CloudPatchRecord {
            id: id.into(),
            share_code: format!("HH-{id}"),
            title: format!("Patch {id}"),
            description: String::new(),
            repo_name: "repo".into(),
            base_branch: "main".into(),
            author_id: LOCAL_USER_ID.into(),
            author_email: "local@git-hedgehog.app".into(),
            patch_content: content.into(),
            created_at,
        }
    }

    #[test]
    fn imports_only_local_rows_and_does_not_overwrite_corrupt_data() {
        let dir = std::env::temp_dir().join(format!("hedgehog-local-db-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let legacy = LocalDb {
            patches_sorted: false,
            workspaces: vec![
                WorkspaceRecord {
                    id: "local-ws".into(),
                    user_id: LOCAL_USER_ID.into(),
                    name: "Local".into(),
                    description: String::new(),
                    repo_paths: vec!["/local".into()],
                    updated_at: 1,
                },
                WorkspaceRecord {
                    id: "foreign-ws".into(),
                    user_id: "other-user".into(),
                    name: "Foreign".into(),
                    description: String::new(),
                    repo_paths: vec!["/other".into()],
                    updated_at: 2,
                },
            ],
            cloud_patches: vec![
                sample_patch("local-p", "diff --git a/a b/a\n", 1),
                CloudPatchRecord {
                    author_id: "other-user".into(),
                    ..sample_patch("foreign-p", "diff --git a/b b/b\n", 2)
                },
            ],
        };
        let legacy_json = serde_json::to_string(&legacy).unwrap();
        fs::write(dir.join("local_db.json"), &legacy_json).unwrap();

        let store = LocalStore::in_dir(&dir);
        let workspaces = store.load_workspaces().unwrap();
        assert_eq!(workspaces.len(), 1);
        assert_eq!(workspaces[0].id, "local-ws");
        assert_eq!(store.read_patch_body("local-p").unwrap(), "diff --git a/a b/a\n");

        store
            .save_workspace(WorkspaceRecord {
                id: "new-ws".into(),
                user_id: LOCAL_USER_ID.into(),
                name: "New".into(),
                description: String::new(),
                repo_paths: vec!["/new".into()],
                updated_at: 3,
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("local_db.json")).unwrap(),
            legacy_json
        );

        fs::write(dir.join("offline_db.json"), "{corrupt").unwrap();
        assert!(store.load_workspaces().is_err());
        assert!(store.delete_workspace("new-ws").is_err());
        assert_eq!(
            fs::read_to_string(dir.join("offline_db.json")).unwrap(),
            "{corrupt"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn stores_patch_bodies_in_sidecars_and_paginates_with_keyset_cursor() {
        let dir = std::env::temp_dir().join(format!("hedgehog-sidecar-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let store = LocalStore::in_dir(&dir);

        store.save_patch(sample_patch("p1", "diff-1", 10)).unwrap();
        store.save_patch(sample_patch("p2", "diff-2", 20)).unwrap();
        store.save_patch(sample_patch("p3", "diff-3", 20)).unwrap();
        store.save_patch(sample_patch("p4", "diff-4", 30)).unwrap();

        let (page1, has_more1) = store.list_patches_after(None, 2).unwrap();
        assert!(has_more1);
        assert_eq!(page1.len(), 2);
        assert_eq!(page1[0].id, "p4");
        assert_eq!(page1[1].id, "p3");
        assert!(page1[0].patch_content.is_empty());

        // Delete an item from page 1 before fetching page 2 — keyset pagination must not skip rows.
        store.delete_patch("p4").unwrap();
        let cursor = PatchPageCursor {
            created_at: page1[1].created_at,
            id: page1[1].id.clone(),
        };
        let (page2, has_more2) = store.list_patches_after(Some(&cursor), 2).unwrap();
        assert!(!has_more2);
        assert_eq!(page2.len(), 2);
        assert_eq!(page2[0].id, "p2");
        assert_eq!(page2[1].id, "p1");
        assert_eq!(store.read_patch_body("p2").unwrap(), "diff-2");

        // Restoring an older backup of offline_db.json must NOT sweep newer sidecar files.
        let backup = fs::read(dir.join("offline_db.json")).unwrap();
        store.save_patch(sample_patch("p5", "diff-5", 40)).unwrap();
        fs::write(dir.join("offline_db.json"), backup).unwrap();
        store.save_patch(sample_patch("p6", "diff-6", 50)).unwrap();
        assert!(dir.join("offline_patches").join("p5.patch").exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_case_legacy_patch_is_safe_across_read_write_and_delete() {
        let dir = std::env::temp_dir().join(format!("hedgehog-case-{}", rand::random::<u64>()));
        let patches_dir = dir.join("offline_patches");
        fs::create_dir_all(&patches_dir).unwrap();
        let store = LocalStore::in_dir(&dir);

        // Seed a legacy mixed-case sidecar `ABC.patch` on disk.
        let legacy_db = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: vec![CloudPatchRecord {
                patch_content: String::new(),
                ..sample_patch("ABC", "", 10)
            }],
        };
        fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&legacy_db).unwrap(),
        )
        .unwrap();
        fs::write(patches_dir.join("ABC.patch"), "LEGACY_UPPER_BODY").unwrap();

        // 1. Reading lowercase `"abc"` MUST NOT return `"ABC"`'s legacy file even on Windows/macOS.
        assert!(store.read_patch_body("abc").is_err());
        assert_eq!(store.read_patch_body("ABC").unwrap(), "LEGACY_UPPER_BODY");

        // 2. Writing lowercase `"abc"` MUST migrate `ABC.patch` to its hashed path instead of overwriting it!
        store.save_patch(sample_patch("abc", "LOWER_BODY", 20)).unwrap();
        assert_eq!(store.read_patch_body("ABC").unwrap(), "LEGACY_UPPER_BODY");
        assert_eq!(store.read_patch_body("abc").unwrap(), "LOWER_BODY");

        // 3. Deleting `"ABC"` MUST NOT delete `abc.patch`.
        store.delete_patch("ABC").unwrap();
        assert_eq!(store.read_patch_body("abc").unwrap(), "LOWER_BODY");
        assert!(store.read_patch_body("ABC").is_err());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn locked_sidecar_delete_failure_preserves_metadata_and_body_consistency() {
        let dir = std::env::temp_dir().join(format!("hedgehog-lock-del-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let store = LocalStore::in_dir(&dir);
        store
            .save_patch(sample_patch("locked-patch", "diff --git a/x b/x\n", 10))
            .unwrap();

        let sidecar = dir.join("offline_patches").join("locked-patch.patch");
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::fs::OpenOptionsExt;
            let _held = OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&sidecar)
                .unwrap();
            assert!(store.delete_patch("locked-patch").is_err());
            drop(_held);
            let (rows, _) = store.list_patches_after(None, 10).unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].id, "locked-patch");
            assert_eq!(
                store.read_patch_body("locked-patch").unwrap(),
                "diff --git a/x b/x\n"
            );
        }
        #[cfg(not(target_os = "windows"))]
        {
            assert!(sidecar.exists());
        }

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restoring_legacy_inline_backup_never_overwrites_newer_sidecar_and_paginates_unsorted() {
        let dir = std::env::temp_dir().join(format!("hedgehog-backup-{}", rand::random::<u64>()));
        fs::create_dir_all(&dir).unwrap();
        let store = LocalStore::in_dir(&dir);

        // Save newer sidecar body for `p1` (and a mixed-case legacy sidecar `P2.patch`).
        store
            .save_patch(sample_patch("p1", "LATEST_V2_BODY", 20))
            .unwrap();
        fs::write(dir.join("offline_patches").join("P2.patch"), "LATEST_P2_BODY").unwrap();

        // Simulate restoring an older inline backup (`offline_db.json` with stale inline bodies and unsorted rows).
        let old_backup = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: vec![
                sample_patch("p1", "STALE_V1_INLINE", 10),
                sample_patch("P2", "STALE_P2_INLINE", 30),
                sample_patch("p3", "ONLY_INLINE_BODY", 25),
            ],
        };
        fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&old_backup).unwrap(),
        )
        .unwrap();

        // Unsorted fallback pagination must still return rows in exact `(created_at DESC, id DESC)` order.
        let (page1, more1) = store.list_patches_after(None, 2).unwrap();
        assert!(more1);
        assert_eq!(
            page1.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["P2", "p3"]
        );

        // An unrelated update (saving a workspace) migrates inline rows without overwriting newer sidecars!
        store
            .save_workspace(WorkspaceRecord {
                id: "ws-1".into(),
                user_id: LOCAL_USER_ID.into(),
                name: "WS".into(),
                description: String::new(),
                repo_paths: vec![],
                updated_at: 100,
            })
            .unwrap();

        assert_eq!(
            store.read_patch_body("p1").unwrap(),
            "LATEST_V2_BODY",
            "stale inline backup must NOT overwrite existing newer sidecar p1.patch"
        );
        assert_eq!(
            store.read_patch_body("P2").unwrap(),
            "LATEST_P2_BODY",
            "stale inline backup must NOT overwrite existing legacy mixed-case P2.patch"
        );
        assert_eq!(
            store.read_patch_body("p3").unwrap(),
            "ONLY_INLINE_BODY",
            "patch without an existing sidecar must still be migrated cleanly"
        );

        // After update, sorted streaming pagination returns the exact same keyset order.
        let (sorted_p1, more_s1) = store.list_patches_after(None, 2).unwrap();
        assert!(more_s1);
        assert_eq!(
            sorted_p1.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["P2", "p3"]
        );
        let cursor = PatchPageCursor::from_record(&sorted_p1[1]);
        let (sorted_p2, more_s2) = store.list_patches_after(Some(&cursor), 2).unwrap();
        assert!(!more_s2);
        assert_eq!(
            sorted_p2.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            vec!["p1"]
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_sidecar_recovers_from_inline_backup_and_bsearch_paginates_deep_pages() {
        let dir = std::env::temp_dir().join(format!("hedgehog-corrupt-bsearch-{}", rand::random::<u64>()));
        fs::create_dir_all(dir.join("offline_patches")).unwrap();
        let store = LocalStore::in_dir(&dir);

        // 1. Corrupt non-UTF-8 sidecar on disk + valid inline backup in offline_db.json:
        //    must read valid backup AND repair corrupt sidecar on next update instead of deleting backup!
        fs::write(
            dir.join("offline_patches").join("corrupt-1.patch"),
            b"\xff\xfe\x00corrupted",
        )
        .unwrap();
        let backup_db = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: vec![sample_patch("corrupt-1", "VALID_BACKUP_BODY", 50)],
        };
        fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&backup_db).unwrap(),
        )
        .unwrap();

        assert_eq!(
            store.read_patch_body("corrupt-1").unwrap(),
            "VALID_BACKUP_BODY",
            "read_patch_body must recover from inline backup when sidecar is non-UTF-8 corrupt"
        );
        store
            .save_workspace(WorkspaceRecord {
                id: "ws-repair".into(),
                user_id: LOCAL_USER_ID.into(),
                name: "WS".into(),
                description: String::new(),
                repo_paths: vec![],
                updated_at: 1,
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("offline_patches").join("corrupt-1.patch")).unwrap(),
            "VALID_BACKUP_BODY",
            "update_inner must repair corrupt sidecar with valid inline backup rather than wiping backup"
        );

        // 2. Write 2,000 sorted patches in NDJSON format and verify first, middle, and last pages via binary search.
        let mut big_patches = Vec::with_capacity(2_000);
        for i in (0..2_000).rev() {
            big_patches.push(CloudPatchRecord {
                patch_content: String::new(),
                ..sample_patch(&format!("p-{i:04}"), "", 1_000_000 + (i as i64) / 2)
            });
        }
        let big_db = LocalDb {
            patches_sorted: true,
            workspaces: vec![],
            cloud_patches: big_patches,
        };
        {
            let mut f = BufWriter::new(File::create(dir.join("offline_db.json")).unwrap());
            LocalDb::write_db_ndjson(&mut f, &big_db).unwrap();
            f.flush().unwrap();
        }
        // Standard serde_json::from_slice must still parse the NDJSON file cleanly.
        let parsed: LocalDb =
            serde_json::from_slice(&fs::read(dir.join("offline_db.json")).unwrap()).unwrap();
        assert_eq!(parsed.cloud_patches.len(), 2_000);

        // First 50
        let (first, more_first) = store.list_patches_after(None, 50).unwrap();
        assert!(more_first);
        assert_eq!(first.len(), 50);
        assert_eq!(first[0].id, "p-1999");
        assert_eq!(first[49].id, "p-1950");

        // Middle 50 (after p-1000 -> p-0999 .. p-0950)
        let mid_cursor = PatchPageCursor {
            created_at: 1_000_000 + 500,
            id: "p-1000".into(),
        };
        let (mid, more_mid) = store.list_patches_after(Some(&mid_cursor), 50).unwrap();
        assert!(more_mid);
        assert_eq!(mid.len(), 50);
        assert_eq!(mid[0].id, "p-0999");
        assert_eq!(mid[49].id, "p-0950");

        // Last 50 (after p-0050 -> p-0049 .. p-0000)
        let last_cursor = PatchPageCursor {
            created_at: 1_000_000 + 25,
            id: "p-0050".into(),
        };
        let (last, more_last) = store.list_patches_after(Some(&last_cursor), 50).unwrap();
        assert!(!more_last);
        assert_eq!(last.len(), 50);
        assert_eq!(last[0].id, "p-0049");
        assert_eq!(last[49].id, "p-0000");

        // Past end (after p-0000 -> empty)
        let end_cursor = PatchPageCursor::from_record(&last[49]);
        let (empty, more_end) = store.list_patches_after(Some(&end_cursor), 50).unwrap();
        assert!(!more_end);
        assert!(empty.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn korean_utf8_ndjson_bsearch_and_corrupt_patch_never_replaces_valid_backup() {
        let dir = std::env::temp_dir().join(format!("hedgehog-ko-corrupt-{}", rand::random::<u64>()));
        fs::create_dir_all(dir.join("offline_patches")).unwrap();
        let store = LocalStore::in_dir(&dir);

        // 1. Save 150 Korean-titled patches (exceeding the 32 KiB binary-search threshold)
        //    and paginate every single page via `list_patches_after` — must NEVER fail with
        //    UTF-8 InvalidData when binary-search `mid` lands inside a 3-byte Korean character.
        let mut ko_patches = Vec::with_capacity(150);
        for i in (0..150).rev() {
            ko_patches.push(CloudPatchRecord {
                id: format!("ko-{i:03}"),
                share_code: format!("HH-KO-{i:03}"),
                title: format!("한글 제목 패치 {i:03} — 가나다라마바사아자차카타파하 🦔"),
                description: "다국어 본문 설명 테스트입니다".into(),
                repo_name: "깃고슴도치".into(),
                base_branch: "메인".into(),
                author_id: LOCAL_USER_ID.into(),
                author_email: "local@git-hedgehog.app".into(),
                patch_content: String::new(),
                created_at: 2_000_000 + i as i64,
            });
        }
        let ko_db = LocalDb {
            patches_sorted: true,
            workspaces: vec![],
            cloud_patches: ko_patches,
        };
        {
            let mut f = BufWriter::new(File::create(dir.join("offline_db.json")).unwrap());
            LocalDb::write_db_ndjson(&mut f, &ko_db).unwrap();
            f.flush().unwrap();
        }
        assert!(
            fs::metadata(dir.join("offline_db.json")).unwrap().len() > 32 * 1024,
            "Korean NDJSON file must exceed 32 KiB so binary search executes"
        );

        let mut seen_ids = Vec::new();
        let mut cursor: Option<PatchPageCursor> = None;
        loop {
            let (page, has_more) = store.list_patches_after(cursor.as_ref(), 50).unwrap();
            if page.is_empty() {
                break;
            }
            cursor = page.last().map(PatchPageCursor::from_record);
            seen_ids.extend(page.into_iter().map(|p| p.id));
            if !has_more {
                break;
            }
        }
        let expected_ids: Vec<String> = (0..150).rev().map(|i| format!("ko-{i:03}")).collect();
        assert_eq!(seen_ids, expected_ids);

        // 2. Corrupt UTF-8 text or broken Base64 sidecar MUST NOT shadow or replace a valid
        //    structured Git diff backup in `offline_db.json` or `local_db.json`.
        let valid_diff = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+new\n";
        // Base64 of `valid_diff`
        let valid_b64 = "HEDGEHOG-RAW-PATCH-BASE64-V1\nZGlmZiAtLWdpdCBhL2EudHh0IGIvYS50eHQKLS0tIGEvYS50eHQKKysrIGIvYS50eHQKQEAgLTEgKzEgQEAKLW9sZAorbmV3Cg==";
        assert!(looks_like_structured_patch(valid_diff));
        assert!(looks_like_structured_patch(valid_b64));
        let backup_db = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: vec![
                sample_patch("utf8-corrupt", valid_diff, 100),
                sample_patch("b64-corrupt", valid_b64, 101),
            ],
        };
        fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&backup_db).unwrap(),
        )
        .unwrap();
        fs::write(
            dir.join("offline_patches").join("utf8-corrupt.patch"),
            "corrupted-garbage-not-a-diff",
        )
        .unwrap();
        fs::write(
            dir.join("offline_patches").join("b64-corrupt.patch"),
            "HEDGEHOG-RAW-PATCH-BASE64-V1\n!!!INVALID_BASE64!!!",
        )
        .unwrap();

        assert_eq!(store.read_patch_body("utf8-corrupt").unwrap(), valid_diff);
        assert_eq!(store.read_patch_body("b64-corrupt").unwrap(), valid_b64);

        // Unrelated update must repair BOTH corrupt sidecars from the valid inline backups!
        store
            .save_workspace(WorkspaceRecord {
                id: "ws-heal".into(),
                user_id: LOCAL_USER_ID.into(),
                name: "Heal".into(),
                description: String::new(),
                repo_paths: vec![],
                updated_at: 1,
            })
            .unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("offline_patches").join("utf8-corrupt.patch")).unwrap(),
            valid_diff
        );
        assert_eq!(
            fs::read_to_string(dir.join("offline_patches").join("b64-corrupt.patch")).unwrap(),
            valid_b64
        );

        // 3. Corrupt canonical hashed sidecar `h_<sha256("ABC")>.patch` colliding with valid legacy
        //    `ABC.patch` when saving `"abc"`: MUST rescue `ABC.patch` instead of deleting it!
        let hashed_abc = LocalDb::sidecar_filename("ABC").unwrap();
        fs::write(dir.join("offline_patches").join("ABC.patch"), valid_diff).unwrap();
        fs::write(
            dir.join("offline_patches").join(&hashed_abc),
            "HEDGEHOG-RAW-PATCH-BASE64-V1\n!broken!",
        )
        .unwrap();
        store.save_patch(sample_patch("abc", valid_b64, 200)).unwrap();
        assert_eq!(
            store.read_patch_body("ABC").unwrap(),
            valid_diff,
            "valid legacy ABC.patch must rescue corrupt canonical hashed sidecar instead of being deleted"
        );
        assert_eq!(store.read_patch_body("abc").unwrap(), valid_b64);

        // 4. Attempting to upsert a corrupt patch body over an existing valid patch MUST be rejected
        //    while keeping the valid backup untouched on disk.
        assert!(
            store
                .save_patch(sample_patch("abc", "HEDGEHOG-RAW-PATCH-BASE64-V1\n!!!", 201))
                .is_err()
        );
        assert!(store.save_patch(sample_patch("abc", "   \n", 202)).is_err());
        assert!(store.save_patch(sample_patch("abc", "bad\0nul", 203)).is_err());
        assert_eq!(store.read_patch_body("abc").unwrap(), valid_b64);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn truncated_patch_recovers_backup_and_deleted_patch_never_reappears_from_legacy_db() {
        let dir = std::env::temp_dir().join(format!("hedgehog-trunc-del-{}", rand::random::<u64>()));
        fs::create_dir_all(dir.join("offline_patches")).unwrap();
        let store = LocalStore::in_dir(&dir);

        let full_diff = "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n--- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,4 @@\n fn main() {\n-    old();\n+    new();\n+    extra();\n }\n";
        let full_b64 = "HEDGEHOG-RAW-PATCH-BASE64-V1\nZGlmZiAtLWdpdCBhL2EudHh0IGIvYS50eHQKLS0tIGEvYS50eHQKKysrIGIvYS50eHQKQEAgLTEgKzEgQEAKLW9sZAorbmV3Cg==";
        // Truncated Base64 on a 4-char boundary: decodes to `"diff --git a/a.txt b/a.t"` (truncated!)
        let trunc_b64 = "HEDGEHOG-RAW-PATCH-BASE64-V1\nZGlmZiAtLWdpdCBhL2EudHh0IGIvYS50";

        let truncated_variants: &[(&str, &str)] = &[
            (
                "trunc-mid-hunk",
                "diff --git a/app.rs b/app.rs\nindex 1111111..2222222 100644\n--- a/app.rs\n+++ b/app.rs\n@@ -1,3 +1,4 @@\n fn main() {\n",
            ),
            ("trunc-mid-line", &full_diff[..full_diff.len() - 3]),
            (
                "trunc-no-hunk",
                "diff --git a/app.rs b/app.rs\n--- a/app.rs\n+++ b/app.rs\n",
            ),
            (
                "trunc-index",
                "diff --git a/new.rs b/new.rs\nnew file mode 100644\nindex 0000000..1234567\n",
            ),
            (
                "trunc-second-file",
                "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1 +1 @@\n-x\n+y\ndiff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n",
            ),
        ];

        let mut rows: Vec<CloudPatchRecord> = truncated_variants
            .iter()
            .enumerate()
            .map(|(i, (id, _))| sample_patch(id, full_diff, 100 + i as i64))
            .collect();
        rows.push(sample_patch("trunc-b64", full_b64, 200));

        let backup_db = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: rows,
        };
        fs::write(
            dir.join("offline_db.json"),
            serde_json::to_vec(&backup_db).unwrap(),
        )
        .unwrap();

        for (id, bad_body) in truncated_variants {
            fs::write(dir.join("offline_patches").join(format!("{id}.patch")), bad_body).unwrap();
            assert_eq!(
                store.read_patch_body(id).unwrap(),
                full_diff,
                "{id}: truncated sidecar must recover full backup"
            );
        }
        fs::write(dir.join("offline_patches").join("trunc-b64.patch"), trunc_b64).unwrap();
        assert_eq!(
            store.read_patch_body("trunc-b64").unwrap(),
            full_b64,
            "truncated Base64 sidecar must recover full Base64 backup"
        );

        // Next update must repair EVERY truncated sidecar from its valid backup instead of wiping backup!
        store
            .save_workspace(WorkspaceRecord {
                id: "ws-repair-trunc".into(),
                user_id: LOCAL_USER_ID.into(),
                name: "Repair".into(),
                description: String::new(),
                repo_paths: vec![],
                updated_at: 1,
            })
            .unwrap();
        for (id, _) in truncated_variants {
            assert_eq!(
                fs::read_to_string(dir.join("offline_patches").join(format!("{id}.patch"))).unwrap(),
                full_diff,
                "{id}: update_inner must repair truncated sidecar"
            );
        }
        assert_eq!(
            fs::read_to_string(dir.join("offline_patches").join("trunc-b64.patch")).unwrap(),
            full_b64
        );

        // 2. Deleted patch MUST NEVER reappear from untouched legacy `local_db.json`.
        let del_dir = std::env::temp_dir().join(format!("hedgehog-del-legacy-{}", rand::random::<u64>()));
        fs::create_dir_all(&del_dir).unwrap();
        let legacy_db = LocalDb {
            patches_sorted: false,
            workspaces: vec![],
            cloud_patches: vec![
                sample_patch("keep-p", full_diff, 10),
                sample_patch("del-p", full_diff, 20),
            ],
        };
        fs::write(
            del_dir.join("local_db.json"),
            serde_json::to_vec(&legacy_db).unwrap(),
        )
        .unwrap();
        let del_store = LocalStore::in_dir(&del_dir);

        // Delete `del-p` -> migrates remaining `keep-p` to `offline_db.json`, leaves `local_db.json` intact.
        del_store.delete_patch("del-p").unwrap();
        assert!(del_dir.join("local_db.json").exists());
        assert!(
            del_store.read_patch_body("del-p").is_err(),
            "deleted patch MUST NOT be resurrected from legacy local_db.json"
        );
        // Meanwhile, an active patch (`keep-p`) whose sidecar is lost still recovers from `local_db.json`.
        let _ = fs::remove_file(del_dir.join("offline_patches").join("keep-p.patch"));
        assert_eq!(del_store.read_patch_body("keep-p").unwrap(), full_diff);

        let _ = fs::remove_dir_all(&del_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mixed_case_legacy_patch_upsert_retires_stale_legacy_sidecar() {
        let dir = std::env::temp_dir().join(format!("hedgehog-upsert-mix-{}", rand::random::<u64>()));
        let patches_dir = dir.join("offline_patches");
        fs::create_dir_all(&patches_dir).unwrap();
        let old_diff = "diff --git a/a.txt b/a.txt\n--- a/a.txt\n+++ b/a.txt\n@@ -1 +1 @@\n-old\n+v1\n";
        fs::write(patches_dir.join("MyPatch.patch"), old_diff).unwrap();
        let store = LocalStore::in_dir(&dir);

        // Upsert `"MyPatch"` with a plain/custom body: must retire stale `MyPatch.patch` so
        // `read_patch_body("MyPatch")` returns the newly saved body, never `old_diff`.
        let new_body = "plain updated patch notes v2\n";
        store.save_patch(sample_patch("MyPatch", new_body, 100)).unwrap();
        assert!(
            !patches_dir.join("MyPatch.patch").exists(),
            "stale legacy MyPatch.patch must be retired on upsert"
        );
        assert_eq!(store.read_patch_body("MyPatch").unwrap(), new_body);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn h_prefix_and_windows_reserved_patch_ids_never_collide_on_disk() {
        let dir = std::env::temp_dir().join(format!("hedgehog-hprefix-{}", rand::random::<u64>()));
        let store = LocalStore::in_dir(&dir);

        let mixed = "MixedCaseID";
        let mixed_file = LocalDb::sidecar_filename(mixed).unwrap();
        let forged_h_id = mixed_file.strip_suffix(".patch").unwrap().to_string();
        assert_ne!(
            LocalDb::sidecar_filename(&forged_h_id).unwrap(),
            mixed_file,
            "h_-prefixed patch IDs must be hashed to prevent canonical filename collisions"
        );
        assert!(
            LocalDb::sidecar_filename("con").unwrap().starts_with("h_"),
            "Windows reserved device names must be hashed"
        );

        store.save_patch(sample_patch(mixed, "body-mixed\n", 10)).unwrap();
        store
            .save_patch(sample_patch(&forged_h_id, "body-forged\n", 20))
            .unwrap();
        store.save_patch(sample_patch("nul", "body-nul\n", 30)).unwrap();

        assert_eq!(store.read_patch_body(mixed).unwrap(), "body-mixed\n");
        assert_eq!(store.read_patch_body(&forged_h_id).unwrap(), "body-forged\n");
        assert_eq!(store.read_patch_body("nul").unwrap(), "body-nul\n");

        store.delete_patch(&forged_h_id).unwrap();
        assert_eq!(store.read_patch_body(mixed).unwrap(), "body-mixed\n");
        assert!(store.read_patch_body(&forged_h_id).is_err());

        let _ = fs::remove_dir_all(&dir);
    }
}
