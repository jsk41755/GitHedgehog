//! Pure on-device storage for Multi-Repo Workspaces and Saved Patches.
//!
//! All data remains strictly local under the OS user's application data directory
//! (`offline_db.json` + per-patch body sidecars under `offline_patches/`).

use anyhow::{anyhow, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write as _};
use std::path::{Path, PathBuf};

/// Owner identifier for all local on-device records (kept compatible with existing `offline_db.json`).
pub const LOCAL_USER_ID: &str = "local-hedgehog-user";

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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CloudPatchRecord {
    pub id: String,
    pub share_code: String,
    pub title: String,
    pub description: String,
    pub repo_name: String,
    pub base_branch: String,
    #[serde(default = "default_local_user_id")]
    pub author_id: String,
    #[serde(default)]
    pub author_email: String,
    #[serde(default)]
    pub patch_content: String,
    pub created_at: i64,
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
    pub fn list_patches_after(
        &self,
        cursor: Option<&PatchPageCursor>,
        limit: usize,
    ) -> anyhow::Result<(Vec<CloudPatchRecord>, bool)> {
        let page_size = limit.clamp(1, 200);
        let _lock = Self::acquire_shared_lock(&self.dir)?;
        let mut list = LocalDb::load(&self.dir)?.cloud_patches;
        list.sort_by(|a, b| b.created_at.cmp(&a.created_at).then_with(|| b.id.cmp(&a.id)));
        let filtered: Vec<CloudPatchRecord> = list
            .into_iter()
            .filter(|p| match cursor {
                Some(c) => p.created_at < c.created_at || (p.created_at == c.created_at && p.id < c.id),
                None => true,
            })
            .take(page_size + 1)
            .map(|mut p| {
                p.patch_content.clear();
                p
            })
            .collect();
        let has_more = filtered.len() > page_size;
        let rows = filtered.into_iter().take(page_size).collect();
        Ok((rows, has_more))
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

    fn sidecar_filename(patch_id: &str) -> anyhow::Result<String> {
        Self::validate_patch_id(patch_id)?;
        // Keep canonical lowercase ASCII IDs (such as UUIDs) human-readable and collision-free
        // even on case-insensitive filesystems; hash any uppercase or non-ASCII/special-char ID.
        if patch_id.len() <= 128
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

    fn read_dir_exact_entries(dir: &Path) -> HashSet<OsString> {
        let Ok(entries) = fs::read_dir(dir) else {
            return HashSet::new();
        };
        entries.flatten().map(|e| e.file_name()).collect()
    }

    fn exact_filename_in_set(entries: &HashSet<OsString>, expected_name: &str) -> bool {
        entries.contains(OsStr::new(expected_name))
    }

    /// Before writing `canonical_name` (e.g. `abc.patch`), checks whether a differently-cased
    /// legacy sidecar (e.g. `ABC.patch`) already occupies the same case-insensitive slot on disk.
    /// If so, atomically migrates `ABC.patch` to its collision-free hashed filename
    /// (`h_<sha256("ABC")>.patch`) first so writing `abc.patch` on Windows/macOS never destroys
    /// the legacy patch's body.
    fn migrate_colliding_legacy_sidecar(
        patches_dir: &Path,
        canonical_name: &str,
        exact_entries: &mut HashSet<OsString>,
    ) -> anyhow::Result<Option<(PathBuf, PathBuf)>> {
        let target_lower = canonical_name.to_ascii_lowercase();
        let colliding_name = exact_entries
            .iter()
            .filter_map(|name| name.to_str())
            .find(|name| *name != canonical_name && name.to_ascii_lowercase() == target_lower)
            .map(str::to_string);
        let Some(old_name) = colliding_name else {
            return Ok(None);
        };
        let Some(legacy_id) = old_name.strip_suffix(".patch") else {
            return Ok(None);
        };
        let migrated_name = Self::sidecar_filename(legacy_id)?;
        let old_path = patches_dir.join(&old_name);
        let new_path = patches_dir.join(&migrated_name);
        if migrated_name == old_name {
            return Ok(None);
        }
        if !Self::exact_filename_in_set(exact_entries, &migrated_name) {
            fs::rename(&old_path, &new_path)?;
            exact_entries.remove(OsStr::new(&old_name));
            exact_entries.insert(OsString::from(&migrated_name));
            Ok(Some((old_path, new_path)))
        } else {
            // Canonical hashed copy already exists; stage away the stale legacy duplicate so
            // creating `canonical_name` gets the exact lowercase directory entry on NTFS/APFS.
            let staged = patches_dir.join(format!(".mig-{}.tmp", rand::random::<u64>()));
            fs::rename(&old_path, &staged)?;
            exact_entries.remove(OsStr::new(&old_name));
            Ok(Some((old_path, staged)))
        }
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
            fs::rename(&tmp, &target)?;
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

    /// Reads a single local patch body directly from its sidecar file without parsing
    /// `offline_db.json`, verifying exact case-sensitive filenames so `abc` can never
    /// accidentally read `ABC.patch` on Windows/macOS. Falls back to legacy inline JSON rows.
    fn read_patch_body(dir: &Path, patch_id: &str) -> anyhow::Result<String> {
        let canonical_name = Self::sidecar_filename(patch_id)?;
        let patches_dir = dir.join("offline_patches");
        let exact_entries = Self::read_dir_exact_entries(&patches_dir);

        if Self::exact_filename_in_set(&exact_entries, &canonical_name) {
            let target = patches_dir.join(&canonical_name);
            match fs::read_to_string(&target) {
                Ok(content) if !content.is_empty() => return Ok(content),
                Ok(_) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && Self::exact_filename_in_set(&exact_entries, &legacy_name)
        {
            let legacy_target = patches_dir.join(legacy_name);
            if let Ok(content) = fs::read_to_string(&legacy_target)
                && !content.is_empty()
            {
                return Ok(content);
            }
        }
        // Backwards-compatible fallback for legacy inline JSON rows.
        let db = Self::load(dir)?;
        let Some(row) = db.cloud_patches.into_iter().find(|p| p.id == patch_id) else {
            return Err(anyhow!("Patch not found locally"));
        };
        if !row.patch_content.is_empty() {
            return Ok(row.patch_content);
        }
        // If `offline_db.json` has the metadata row but its sidecar was lost during a manual restore,
        // read the body from the untouched legacy `local_db.json` backup if present.
        if let Ok(Some(legacy_db)) = Self::load_file(&dir.join("local_db.json"))
            && let Some(legacy_row) = legacy_db
                .cloud_patches
                .into_iter()
                .find(|p| p.id == patch_id && !p.patch_content.is_empty())
        {
            return Ok(legacy_row.patch_content);
        }
        Err(anyhow!("Saved patch content is missing for '{patch_id}'"))
    }

    /// Stages all existing sidecars belonging strictly to `patch_id` by renaming them to
    /// temporary `.del-*.tmp` paths BEFORE committing `offline_db.json`. On Windows, renaming
    /// a locked file fails immediately while `offline_db.json` is still untouched, preventing
    /// metadata/body drift. Verifies BOTH exact on-disk filename casing AND absence of any
    /// case-colliding remaining active patch so deleting `ABC` can never delete `abc.patch`.
    fn stage_delete_patch_sidecars(
        dir: &Path,
        patch_id: &str,
        remaining_patches: &[CloudPatchRecord],
        exact_entries: &HashSet<OsString>,
    ) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
        let patches_dir = dir.join("offline_patches");
        let active_lower: HashSet<String> = remaining_patches
            .iter()
            .flat_map(|p| {
                let mut names = Vec::with_capacity(2);
                let canonical = Self::sidecar_filename(&p.id).ok();
                if let Some(ref c) = canonical {
                    names.push(c.to_ascii_lowercase());
                }
                if let Some(legacy) = Self::legacy_sidecar_filename(&p.id) {
                    let has_canonical = canonical
                        .as_deref()
                        .is_some_and(|c| Self::exact_filename_in_set(exact_entries, c));
                    if !has_canonical {
                        names.push(legacy.to_ascii_lowercase());
                    }
                }
                names
            })
            .collect();
        let mut candidates = Vec::with_capacity(2);
        if let Ok(canonical_name) = Self::sidecar_filename(patch_id)
            && Self::exact_filename_in_set(exact_entries, &canonical_name)
        {
            candidates.push(patches_dir.join(canonical_name));
        }
        if let Some(legacy_name) = Self::legacy_sidecar_filename(patch_id)
            && !active_lower.contains(&legacy_name.to_ascii_lowercase())
            && Self::exact_filename_in_set(exact_entries, &legacy_name)
        {
            candidates.push(patches_dir.join(legacy_name));
        }
        let mut staged: Vec<(PathBuf, PathBuf)> = Vec::new();
        for orig in candidates {
            let parent = orig.parent().expect("patch parent dir");
            let temp = parent.join(format!(".del-{}.tmp", rand::random::<u64>()));
            match fs::rename(&orig, &temp) {
                Ok(()) => staged.push((orig, temp)),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    for (prev_orig, prev_temp) in staged {
                        let _ = fs::rename(prev_temp, prev_orig);
                    }
                    return Err(e.into());
                }
            }
        }
        Ok(staged)
    }

    fn insert_patch(dir: &Path, patch: CloudPatchRecord) -> anyhow::Result<()> {
        Self::validate_patch_id(&patch.id)?;
        ensure!(!patch.patch_content.is_empty(), "Saved patch content is empty");
        Self::update(dir, |db| {
            db.cloud_patches.retain(|existing| existing.id != patch.id);
            db.cloud_patches.insert(0, patch);
        })
    }

    fn delete_patch(dir: &Path, patch_id: &str) -> anyhow::Result<()> {
        Self::validate_patch_id(patch_id)?;
        Self::update_inner(dir, Some(patch_id), |db| {
            db.cloud_patches.retain(|p| p.id != patch_id);
        })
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
        Self::update_inner(dir, None, change)
    }

    fn update_inner(
        dir: &Path,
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
        let mut exact_entries = Self::read_dir_exact_entries(&patches_dir);
        let mut newly_created_sidecars: Vec<PathBuf> = Vec::new();
        let mut migrated_sidecars: Vec<(PathBuf, PathBuf)> = Vec::new();
        let mut temp_migrated_cleanup: VecDeque<PathBuf> = VecDeque::new();

        let rollback_writes = |created: Vec<PathBuf>, migrated: Vec<(PathBuf, PathBuf)>| {
            for path in created {
                let _ = fs::remove_file(path);
            }
            for (orig, moved) in migrated.into_iter().rev() {
                let _ = fs::rename(moved, orig);
            }
        };

        for p in &mut db.cloud_patches {
            if !p.patch_content.is_empty() {
                let canonical_name = Self::sidecar_filename(&p.id)?;
                if let Some((orig, moved)) =
                    Self::migrate_colliding_legacy_sidecar(&patches_dir, &canonical_name, &mut exact_entries)?
                {
                    if moved
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(".mig-"))
                    {
                        temp_migrated_cleanup.push_back(moved.clone());
                    }
                    migrated_sidecars.push((orig, moved));
                }
                let existed = Self::exact_filename_in_set(&exact_entries, &canonical_name);
                match Self::write_patch_body_exact(&patches_dir, &canonical_name, &p.patch_content) {
                    Ok(written) => {
                        if !existed {
                            newly_created_sidecars.push(written);
                            exact_entries.insert(OsString::from(&canonical_name));
                        }
                        p.patch_content.clear();
                    }
                    Err(e) => {
                        rollback_writes(newly_created_sidecars, migrated_sidecars);
                        return Err(e);
                    }
                }
            }
        }

        // Stage deletion of the target sidecar(s) BEFORE committing `offline_db.json` so a
        // locked sidecar on Windows aborts cleanly without leaving metadata and disk out of sync.
        let staged_deletes = if let Some(del_id) = deleted_patch_id {
            match Self::stage_delete_patch_sidecars(dir, del_id, &db.cloud_patches, &exact_entries) {
                Ok(staged) => staged,
                Err(e) => {
                    rollback_writes(newly_created_sidecars, migrated_sidecars);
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
            serde_json::to_writer(&mut file, &db)?;
            file.flush()?;
            file.get_ref().sync_all()?;
            drop(file);
            fs::rename(&tmp, dir.join("offline_db.json"))?;
            Ok(())
        })();
        if let Err(e) = result {
            let _ = fs::remove_file(&tmp);
            for (orig, temp) in staged_deletes {
                let _ = fs::rename(temp, orig);
            }
            rollback_writes(newly_created_sidecars, migrated_sidecars);
            return Err(e);
        }

        for (_orig, temp) in staged_deletes {
            let _ = fs::remove_file(temp);
        }
        for stale in temp_migrated_cleanup {
            let _ = fs::remove_file(stale);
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
}
