use notify::event::ModifyKind;
#[cfg(any(target_os = "linux", test))]
use notify::event::{CreateKind, RemoveKind, RenameMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const MAX_LINUX_WATCHED_DIRS: usize = 4096;
#[cfg(target_os = "linux")]
const MAX_PENDING_NEW_DIRS: usize = 256;
#[cfg(target_os = "linux")]
const LINUX_WATCH_RECLAIM_INTERVAL: Duration = Duration::from_secs(30);

const INDEX_RELOAD_BASE_BACKOFF_MS: u64 = 500;
const INDEX_RELOAD_MAX_BACKOFF_MS: u64 = 15_000;
const REFRESH_RETRY_BASE_BACKOFF_MS: u64 = 1_500;
const REFRESH_RETRY_MAX_BACKOFF_MS: u64 = 15_000;

fn index_reload_backoff_for_failure(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(5);
    let ms = INDEX_RELOAD_BASE_BACKOFF_MS
        .saturating_mul(1u64 << shift)
        .min(INDEX_RELOAD_MAX_BACKOFF_MS);
    Duration::from_millis(ms)
}

fn refresh_retry_backoff_for_failure(consecutive_failures: u32) -> Duration {
    let shift = consecutive_failures.saturating_sub(1).min(4);
    let ms = REFRESH_RETRY_BASE_BACKOFF_MS
        .saturating_mul(1u64 << shift)
        .min(REFRESH_RETRY_MAX_BACKOFF_MS);
    Duration::from_millis(ms)
}

const NOISY_WORKTREE_DIRS: &[&str] = &["target", "node_modules", "dist", ".next", ".venv", "__pycache__"];

/// Git-tracked files and their ancestor directories that live under otherwise noisy
/// directory names (e.g., a Git-tracked `dist/bundle.js` or `target/config.toml`).
/// Paths present here bypass the build-artifact noise filter so edits auto-refresh immediately
/// while untracked build output (`target/debug/...`, `node_modules/...`) stays filtered.
#[derive(Debug, Default)]
struct TrackedNoisyPaths {
    files: HashSet<String>,
    dirs: HashSet<String>,
}

impl TrackedNoisyPaths {
    fn is_empty(&self) -> bool {
        self.files.is_empty() && self.dirs.is_empty()
    }

    fn normalize_rel(rel: &Path) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for comp in rel.components() {
            match comp {
                Component::Normal(s) => {
                    let text = s.to_string_lossy();
                    if cfg!(target_os = "windows") {
                        parts.push(text.to_ascii_lowercase());
                    } else {
                        parts.push(text.into_owned());
                    }
                }
                Component::CurDir => {}
                _ => return None,
            }
        }
        if parts.is_empty() {
            None
        } else {
            Some(parts.join("/"))
        }
    }

    fn insert_git_path(&mut self, git_rel: &str) {
        let trimmed = git_rel.trim_matches('/');
        if trimmed.is_empty() {
            return;
        }
        if !trimmed.split('/').any(is_noisy_worktree_dir) {
            return;
        }
        let norm = if cfg!(target_os = "windows") {
            trimmed.to_ascii_lowercase()
        } else {
            trimmed.to_string()
        };
        let mut split_pos = norm.rfind('/');
        while let Some(pos) = split_pos {
            let dir = &norm[..pos];
            self.dirs.insert(dir.to_string());
            split_pos = dir.rfind('/');
        }
        self.files.insert(norm);
    }

    fn contains_tracked_rel(&self, rel: &Path) -> bool {
        if self.is_empty() {
            return false;
        }
        let Some(norm) = Self::normalize_rel(rel) else {
            return false;
        };
        self.files.contains(&norm) || self.dirs.contains(&norm)
    }
}

/// Loads Git-tracked files under otherwise noisy directory names (`dist/`, `target/`, etc.).
/// Returns `None` when Git fails or exits non-zero (e.g. transient `.git/index.lock` or I/O
/// error) so callers preserve the previously known tracked set and retry instead of wiping it.
fn load_tracked_noisy_paths(repo_path: &Path) -> Option<TrackedNoisyPaths> {
    let mut tracked = TrackedNoisyPaths::default();
    if !repo_path.join(".git").exists() {
        return Some(tracked);
    }
    let git_bin = crate::git_exec::detect_git_binary().ok()?;
    let stdout = crate::git_cmd::GitCmd::in_repo(&git_bin, repo_path)
        .args(["ls-files", "--cached", "-z"])
        .run_bytes()
        .ok()?;
    // Scan raw NUL-delimited bytes in place so non-noisy paths allocate nothing.
    for entry in stdout.split(|&b| b == 0).filter(|e| !e.is_empty()) {
        if entry
            .split(|&b| b == b'/')
            .any(|seg| std::str::from_utf8(seg).is_ok_and(is_noisy_worktree_dir))
            && let Ok(path) = std::str::from_utf8(entry)
        {
            tracked.insert_git_path(path);
        }
    }
    Some(tracked)
}

/// Classifies a filesystem event into `(removed_paths, candidate_added_paths)` for Linux
/// non-recursive watch maintenance without performing synchronous disk I/O in the callback:
/// - Explicitly ignores `CreateKind::File` and `RemoveKind::File` so bulk file creation/deletion
///   never triggers `stat()` calls or scans `watched_dirs`.
/// - Covers folder creation, folder removal, AND directory renames/moves
///   (`Modify(ModifyKind::Name(From | To | Both | Any))`).
#[cfg(any(target_os = "linux", test))]
fn classify_linux_dir_event(event: &Event) -> (Vec<PathBuf>, Vec<PathBuf>) {
    match event.kind {
        EventKind::Create(CreateKind::File) | EventKind::Remove(RemoveKind::File) => (Vec::new(), Vec::new()),
        EventKind::Create(_) => (Vec::new(), event.paths.clone()),
        EventKind::Remove(_) => (event.paths.clone(), Vec::new()),
        EventKind::Modify(ModifyKind::Name(mode)) => match mode {
            RenameMode::From => (event.paths.clone(), Vec::new()),
            RenameMode::To => (Vec::new(), event.paths.clone()),
            RenameMode::Both => {
                let removed = event.paths.first().cloned().into_iter().collect();
                let added = event.paths.get(1).cloned().into_iter().collect();
                (removed, added)
            }
            _ => {
                // `RenameMode::Any` / `Other`: defer disk inspection to the background sync worker
                // by queuing paths as both possible removals (if already watched and vanished) and
                // possible new directories (if existing non-symlink directory).
                (event.paths.clone(), event.paths.clone())
            }
        },
        _ => (Vec::new(), Vec::new()),
    }
}

/// Low-overhead filesystem watcher for automatic repository status/graph refresh.
/// - Uses lock-free atomic flags instead of unbounded channels so large checkouts never accumulate
///   thousands of queued events.
/// - Ignores read/access/metadata events (including on `.git/index` so `git status`/`ls-files`
///   never triggers an infinite reload loop) and noisy internal `.git/` / build artifact writes.
/// - Watches external `git_dir` / `git_common_dir` for linked worktrees and submodules.
/// - On Linux (`inotify`), all dynamic directory watch/unwatch/reclaim maintenance runs in a
///   coalesced background worker so UI `poll_changed()` stays strictly O(1) lock-free.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatcherSeq {
    pub change: u64,
    pub meta: u64,
}

pub struct RepoWatcher {
    #[cfg(target_os = "linux")]
    watcher: Arc<Mutex<RecommendedWatcher>>,
    #[cfg(not(target_os = "linux"))]
    _watcher: RecommendedWatcher,
    repo_path: PathBuf,
    tracked_noisy: Arc<RwLock<TrackedNoisyPaths>>,
    index_dirty: Arc<AtomicBool>,
    index_reload_in_flight: Arc<AtomicBool>,
    index_reload_failures: Arc<AtomicU32>,
    index_reload_retry_after: Arc<Mutex<Option<Instant>>>,
    saw_noisy_during_reload: Arc<AtomicBool>,
    change_seq: Arc<AtomicU64>,
    acked_seq: AtomicU64,
    meta_seq: Arc<AtomicU64>,
    acked_meta_seq: AtomicU64,
    last_fired: Mutex<Instant>,
    refresh_retry_pending: AtomicBool,
    refresh_retry_failures: AtomicU32,
    refresh_retry_after: Mutex<Option<Instant>>,
    #[cfg(target_os = "linux")]
    pending_new_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    #[cfg(target_os = "linux")]
    pending_removed_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    #[cfg(target_os = "linux")]
    watched_dirs: Arc<Mutex<HashSet<PathBuf>>>,
    #[cfg(target_os = "linux")]
    linux_dirs_dirty: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    linux_dirs_in_flight: Arc<AtomicBool>,
    #[cfg(target_os = "linux")]
    last_linux_reclaim: Arc<Mutex<Option<Instant>>>,
    #[cfg(target_os = "linux")]
    git_dir_owned: Option<PathBuf>,
    #[cfg(target_os = "linux")]
    git_common_owned: Option<PathBuf>,
}

/// Applies one index-reload result to `tracked_noisy`, returning `true` on success or `false` on
/// transient lookup failure (preserving the previously known tracked set and backing off
/// exponentially so permanently unreadable indexes never spin-poll `git ls-files`).
#[allow(clippy::too_many_arguments)]
fn apply_index_reload_result(
    refreshed: Option<TrackedNoisyPaths>,
    #[cfg(target_os = "linux")] repo_path: &Path,
    tracked_noisy: &Arc<RwLock<TrackedNoisyPaths>>,
    index_dirty: &Arc<AtomicBool>,
    failures: &Arc<AtomicU32>,
    retry_after: &Arc<Mutex<Option<Instant>>>,
    saw_noisy: &Arc<AtomicBool>,
    change_seq: &Arc<AtomicU64>,
    #[cfg(target_os = "linux")] watcher: &Arc<Mutex<RecommendedWatcher>>,
    #[cfg(target_os = "linux")] watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
) -> bool {
    let Some(refreshed) = refreshed else {
        // Keep existing `tracked_noisy` AND `saw_noisy` intact; schedule bounded exponential
        // backoff retry (500ms -> 1s -> 2s -> 4s -> 8s -> 15s cap) until `.git/index` recovers.
        let count = failures.fetch_add(1, Ordering::AcqRel).saturating_add(1);
        let backoff = index_reload_backoff_for_failure(count);
        if let Ok(mut deadline) = retry_after.lock() {
            *deadline = Some(Instant::now() + backoff);
        }
        index_dirty.store(true, Ordering::Release);
        return false;
    };

    failures.store(0, Ordering::Release);
    if let Ok(mut deadline) = retry_after.lock() {
        *deadline = None;
    }

    let has_any_tracked = !refreshed.is_empty();
    let mut had_new_tracked_file = false;
    #[cfg(target_os = "linux")]
    let mut newly_tracked_dirs: Vec<PathBuf> = Vec::new();

    if let Ok(mut guard) = tracked_noisy.write() {
        had_new_tracked_file = refreshed.files.iter().any(|f| !guard.files.contains(f));
        #[cfg(target_os = "linux")]
        {
            newly_tracked_dirs = refreshed
                .dirs
                .iter()
                .filter(|rel| !guard.dirs.contains(*rel))
                .map(|rel| repo_path.join(rel))
                .filter(|p| p.is_dir())
                .collect();
        }
        *guard = refreshed;
    }

    // On Linux, watch strictly newly tracked noisy directories immediately on this
    // background worker (non-recursively, zero `read_dir` subtree scans, skipping any
    // directory already in `watched_dirs`) so the very first edit is captured by inotify
    // without waiting for a UI `poll_changed()` tick.
    #[cfg(target_os = "linux")]
    if !newly_tracked_dirs.is_empty()
        && let (Ok(mut watched), Ok(mut w)) = (watched_dirs.lock(), watcher.lock())
    {
        for d in newly_tracked_dirs {
            if watched.len() >= MAX_LINUX_WATCHED_DIRS {
                break;
            }
            if !watched.contains(&d) && w.watch(&d, RecursiveMode::NonRecursive).is_ok() {
                watched.insert(d);
            }
        }
    }

    let saw_suppressed = saw_noisy.swap(false, Ordering::AcqRel);
    if had_new_tracked_file || (saw_suppressed && has_any_tracked) {
        change_seq.fetch_add(1, Ordering::Release);
    }
    true
}

/// Dispatches a coalesced background reload of Git-tracked files under noisy directory names
/// (e.g. `dist/`, `target/`). Never blocks the caller thread, bumps `change_seq` when a newly
/// tracked noisy file appears (or a noisy worktree event arrived while the reload was pending)
/// so the very first edit after staging a `dist` file is never missed, preserves existing tracked
/// paths + retries with exponential backoff if `git ls-files` fails, and on Linux immediately
/// registers strictly newly added tracked directories non-recursively without re-walking trees.
#[allow(clippy::too_many_arguments)]
fn spawn_index_reload_if_needed(
    repo_path: &Path,
    tracked_noisy: &Arc<RwLock<TrackedNoisyPaths>>,
    index_dirty: &Arc<AtomicBool>,
    in_flight: &Arc<AtomicBool>,
    failures: &Arc<AtomicU32>,
    retry_after: &Arc<Mutex<Option<Instant>>>,
    saw_noisy_during_reload: &Arc<AtomicBool>,
    change_seq: &Arc<AtomicU64>,
    #[cfg(target_os = "linux")] watcher: &Arc<Mutex<RecommendedWatcher>>,
    #[cfg(target_os = "linux")] watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
) {
    if !index_dirty.load(Ordering::Acquire) {
        return;
    }
    if let Ok(deadline) = retry_after.lock()
        && let Some(until) = *deadline
        && Instant::now() < until
    {
        return;
    }
    if in_flight
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let repo_path = repo_path.to_path_buf();
    let tracked_noisy = Arc::clone(tracked_noisy);
    let index_dirty = Arc::clone(index_dirty);
    let in_flight_worker = Arc::clone(in_flight);
    let failures_worker = Arc::clone(failures);
    let retry_after_worker = Arc::clone(retry_after);
    let saw_noisy = Arc::clone(saw_noisy_during_reload);
    let change_seq = Arc::clone(change_seq);
    #[cfg(target_os = "linux")]
    let watcher_worker = Arc::clone(watcher);
    #[cfg(target_os = "linux")]
    let watched_worker = Arc::clone(watched_dirs);
    let spawned = std::thread::Builder::new()
        .name("hedgehog-watcher-index".into())
        .spawn(move || {
            loop {
                index_dirty.store(false, Ordering::Release);
                let refreshed = load_tracked_noisy_paths(&repo_path);
                let ok = apply_index_reload_result(
                    refreshed,
                    #[cfg(target_os = "linux")]
                    &repo_path,
                    &tracked_noisy,
                    &index_dirty,
                    &failures_worker,
                    &retry_after_worker,
                    &saw_noisy,
                    &change_seq,
                    #[cfg(target_os = "linux")]
                    &watcher_worker,
                    #[cfg(target_os = "linux")]
                    &watched_worker,
                );
                if !ok {
                    // Release in-flight and wait for exponential backoff or a fresh `.git/index` write.
                    in_flight_worker.store(false, Ordering::Release);
                    break;
                }

                if !index_dirty.load(Ordering::Acquire) {
                    in_flight_worker.store(false, Ordering::Release);
                    if !index_dirty.load(Ordering::Acquire)
                        || in_flight_worker
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                    {
                        break;
                    }
                }
            }
        });
    if spawned.is_err() {
        in_flight.store(false, Ordering::Release);
    }
}

/// Coalesced background worker on Linux that synchronizes newly created, removed, and renamed/moved
/// directories with `inotify` completely off the UI thread (zero `read_dir`, `stat()`, `watch()`,
/// `unwatch()`, or watcher mutex lock contention during `poll_changed()`).
#[cfg(target_os = "linux")]
#[allow(clippy::too_many_arguments)]
fn spawn_linux_dir_sync_if_needed(
    repo_path: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
    tracked_noisy: &Arc<RwLock<TrackedNoisyPaths>>,
    pending_new_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
    pending_removed_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
    watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
    watcher: &Arc<Mutex<RecommendedWatcher>>,
    last_linux_reclaim: &Arc<Mutex<Option<Instant>>>,
    dirs_dirty: &Arc<AtomicBool>,
    dirs_in_flight: &Arc<AtomicBool>,
) {
    if !dirs_dirty.load(Ordering::Acquire)
        || dirs_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let repo_path = repo_path.to_path_buf();
    let git_dir = git_dir.map(Path::to_path_buf);
    let git_common_dir = git_common_dir.map(Path::to_path_buf);
    let tracked_noisy = Arc::clone(tracked_noisy);
    let pending_new_dirs = Arc::clone(pending_new_dirs);
    let pending_removed_dirs = Arc::clone(pending_removed_dirs);
    let watched_dirs = Arc::clone(watched_dirs);
    let watcher = Arc::clone(watcher);
    let last_linux_reclaim = Arc::clone(last_linux_reclaim);
    let dirs_dirty = Arc::clone(dirs_dirty);
    let in_flight_worker = Arc::clone(dirs_in_flight);

    let spawned = std::thread::Builder::new()
        .name("hedgehog-watcher-linux-dirs".into())
        .spawn(move || {
            loop {
                dirs_dirty.store(false, Ordering::Release);
                let removed: Vec<PathBuf> = match pending_removed_dirs.lock() {
                    Ok(mut q) if !q.is_empty() => q.drain().collect(),
                    _ => Vec::new(),
                };
                let raw_added: Vec<PathBuf> = match pending_new_dirs.lock() {
                    Ok(mut q) if !q.is_empty() => q.drain().collect(),
                    _ => Vec::new(),
                };

                if !removed.is_empty() || !raw_added.is_empty() {
                    let tracked_guard = tracked_noisy.read().ok();
                    let tracked_ref = tracked_guard.as_deref();
                    // Filter `raw_added` on this background worker (off the notify callback AND
                    // off the UI thread) so only existing non-noisy non-symlink directories remain.
                    let mut added: Vec<PathBuf> = raw_added
                        .into_iter()
                        .filter(|p| {
                            !is_noisy_path_with_tracked(
                                p,
                                &repo_path,
                                git_dir.as_deref(),
                                git_common_dir.as_deref(),
                                tracked_ref,
                            ) && p.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink())
                        })
                        .collect();

                    if let (Ok(mut watched), Ok(mut w)) = (watched_dirs.lock(), watcher.lock()) {
                        if !removed.is_empty() {
                            // For ambiguous `RenameMode::Any`, only unwatch paths that no longer
                            // exist as directories on disk (or were explicitly removed/moved-from).
                            let active_removed: Vec<PathBuf> = removed
                                .into_iter()
                                .filter(|rem| {
                                    !rem.symlink_metadata()
                                        .is_ok_and(|m| m.is_dir() && !m.is_symlink())
                                })
                                .collect();
                            if !active_removed.is_empty() {
                                let to_unwatch: Vec<PathBuf> = watched
                                    .iter()
                                    .filter(|p| active_removed.iter().any(|rem| p.starts_with(rem)))
                                    .cloned()
                                    .collect();
                                for stale in to_unwatch {
                                    let _ = w.unwatch(&stale);
                                    watched.remove(&stale);
                                }
                            }
                        }
                        if watched.len() >= MAX_LINUX_WATCHED_DIRS {
                            let should_reclaim = last_linux_reclaim
                                .lock()
                                .map(|mut last| {
                                    let due =
                                        last.is_none_or(|t| t.elapsed() >= LINUX_WATCH_RECLAIM_INTERVAL);
                                    if due {
                                        *last = Some(Instant::now());
                                    }
                                    due
                                })
                                .unwrap_or(false);
                            if should_reclaim {
                                let vanished: Vec<PathBuf> =
                                    watched.iter().filter(|p| !p.is_dir()).cloned().collect();
                                for stale in vanished {
                                    let _ = w.unwatch(&stale);
                                    watched.remove(&stale);
                                }
                            }
                        }
                        added.sort_by_key(|p| p.as_os_str().len());
                        for dir in added {
                            if watched.len() >= MAX_LINUX_WATCHED_DIRS {
                                break;
                            }
                            if watched.contains(&dir) {
                                continue;
                            }
                            watch_linux_subtree(&mut w, &dir, &repo_path, &mut watched, tracked_ref, true);
                        }
                    }
                }

                if !dirs_dirty.load(Ordering::Acquire) {
                    in_flight_worker.store(false, Ordering::Release);
                    if !dirs_dirty.load(Ordering::Acquire)
                        || in_flight_worker
                            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                            .is_err()
                    {
                        break;
                    }
                }
            }
        });
    if spawned.is_err() {
        dirs_in_flight.store(false, Ordering::Release);
    }
}

impl RepoWatcher {
    pub fn watch(repo_path: &Path) -> notify::Result<Self> {
        Self::watch_repo(repo_path, None, None)
    }

    pub fn watch_repo(
        repo_path: &Path,
        git_dir: Option<&Path>,
        git_common_dir: Option<&Path>,
    ) -> notify::Result<Self> {
        let change_seq = Arc::new(AtomicU64::new(0));
        let change_seq_cb = Arc::clone(&change_seq);
        let meta_seq = Arc::new(AtomicU64::new(0));
        let meta_seq_cb = Arc::clone(&meta_seq);
        let (initial_tracked, initial_dirty) = match load_tracked_noisy_paths(repo_path) {
            Some(t) => (t, false),
            None => (TrackedNoisyPaths::default(), true),
        };
        let tracked_noisy = Arc::new(RwLock::new(initial_tracked));
        let tracked_cb = Arc::clone(&tracked_noisy);
        let index_dirty = Arc::new(AtomicBool::new(initial_dirty));
        let index_dirty_cb = Arc::clone(&index_dirty);
        let index_reload_in_flight = Arc::new(AtomicBool::new(false));
        let in_flight_cb = Arc::clone(&index_reload_in_flight);
        let index_reload_failures = Arc::new(AtomicU32::new(if initial_dirty { 1 } else { 0 }));
        let failures_cb = Arc::clone(&index_reload_failures);
        let index_reload_retry_after: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(
            initial_dirty.then(|| Instant::now() + index_reload_backoff_for_failure(1)),
        ));
        let retry_after_cb = Arc::clone(&index_reload_retry_after);
        let saw_noisy_during_reload = Arc::new(AtomicBool::new(false));
        let saw_noisy_cb = Arc::clone(&saw_noisy_during_reload);

        let root_owned = repo_path.to_path_buf();
        let git_dir_owned = git_dir.map(Path::to_path_buf);
        let git_common_owned = git_common_dir
            .filter(|c| git_dir != Some(*c))
            .map(Path::to_path_buf);

        let cb_root = root_owned.clone();
        let cb_git = git_dir_owned.clone();
        let cb_common = git_common_owned.clone();

        #[cfg(target_os = "linux")]
        let pending_new_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        #[cfg(target_os = "linux")]
        let cb_pending = Arc::clone(&pending_new_dirs);
        #[cfg(target_os = "linux")]
        let pending_removed_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        #[cfg(target_os = "linux")]
        let cb_removed = Arc::clone(&pending_removed_dirs);
        #[cfg(target_os = "linux")]
        let watcher_slot: Arc<std::sync::OnceLock<std::sync::Weak<Mutex<RecommendedWatcher>>>> =
            Arc::new(std::sync::OnceLock::new());
        #[cfg(target_os = "linux")]
        let cb_watcher_slot = Arc::clone(&watcher_slot);
        #[cfg(target_os = "linux")]
        let watched_dirs: Arc<Mutex<HashSet<PathBuf>>> = Arc::new(Mutex::new(HashSet::new()));
        #[cfg(target_os = "linux")]
        let cb_watched = Arc::clone(&watched_dirs);
        #[cfg(target_os = "linux")]
        let linux_dirs_dirty = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        let cb_dirs_dirty = Arc::clone(&linux_dirs_dirty);
        #[cfg(target_os = "linux")]
        let linux_dirs_in_flight = Arc::new(AtomicBool::new(false));
        #[cfg(target_os = "linux")]
        let cb_dirs_in_flight = Arc::clone(&linux_dirs_in_flight);
        #[cfg(target_os = "linux")]
        let last_linux_reclaim: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        #[cfg(target_os = "linux")]
        let cb_last_reclaim = Arc::clone(&last_linux_reclaim);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            if is_git_index_event(&res, &cb_root, cb_git.as_deref(), cb_common.as_deref()) {
                // Clear any prior retry backoff since Git just updated `.git/index`.
                failures_cb.store(0, Ordering::Release);
                if let Ok(mut deadline) = retry_after_cb.lock() {
                    *deadline = None;
                }
                index_dirty_cb.store(true, Ordering::Release);
                // Start reloading tracked noisy paths immediately rather than waiting for the
                // next UI `poll_changed()` tick so edits right after `git add` are not missed.
                #[cfg(target_os = "linux")]
                if let Some(w_arc) = cb_watcher_slot.get().and_then(std::sync::Weak::upgrade) {
                    spawn_index_reload_if_needed(
                        &cb_root,
                        &tracked_cb,
                        &index_dirty_cb,
                        &in_flight_cb,
                        &failures_cb,
                        &retry_after_cb,
                        &saw_noisy_cb,
                        &change_seq_cb,
                        &w_arc,
                        &cb_watched,
                    );
                }
                #[cfg(not(target_os = "linux"))]
                spawn_index_reload_if_needed(
                    &cb_root,
                    &tracked_cb,
                    &index_dirty_cb,
                    &in_flight_cb,
                    &failures_cb,
                    &retry_after_cb,
                    &saw_noisy_cb,
                    &change_seq_cb,
                );
            }
            let tracked_guard = tracked_cb.read().ok();
            let tracked_ref = tracked_guard.as_deref();

            #[cfg(target_os = "linux")]
            if let Ok(ref event) = res {
                let (removed_paths, added_paths) = classify_linux_dir_event(event);
                let mut enqueued = false;
                if !removed_paths.is_empty()
                    && let Ok(mut removed) = cb_removed.lock()
                {
                    for p in removed_paths {
                        if removed.len() >= MAX_PENDING_NEW_DIRS {
                            break;
                        }
                        if removed.insert(p) {
                            enqueued = true;
                        }
                    }
                }
                if !added_paths.is_empty()
                    && let Ok(mut pending) = cb_pending.lock()
                {
                    for p in added_paths {
                        if pending.len() >= MAX_PENDING_NEW_DIRS {
                            break;
                        }
                        if !pending.contains(&p)
                            && !is_noisy_path_with_tracked(
                                &p,
                                &cb_root,
                                cb_git.as_deref(),
                                cb_common.as_deref(),
                                tracked_ref,
                            )
                            && pending.insert(p)
                        {
                            enqueued = true;
                        }
                    }
                }
                if enqueued {
                    cb_dirs_dirty.store(true, Ordering::Release);
                    if let Some(w_arc) = cb_watcher_slot.get().and_then(std::sync::Weak::upgrade) {
                        spawn_linux_dir_sync_if_needed(
                            &cb_root,
                            cb_git.as_deref(),
                            cb_common.as_deref(),
                            &tracked_cb,
                            &cb_pending,
                            &cb_removed,
                            &cb_watched,
                            &w_arc,
                            &cb_last_reclaim,
                            &cb_dirs_dirty,
                            &cb_dirs_in_flight,
                        );
                    }
                }
            }

            if should_trigger_refresh_with_tracked(
                &res,
                &cb_root,
                cb_git.as_deref(),
                cb_common.as_deref(),
                tracked_ref,
            ) {
                change_seq_cb.fetch_add(1, Ordering::Release);
                if is_git_meta_event(&res, &cb_root, cb_git.as_deref(), cb_common.as_deref()) {
                    meta_seq_cb.fetch_add(1, Ordering::Release);
                }
            } else if (index_dirty_cb.load(Ordering::Acquire) || in_flight_cb.load(Ordering::Acquire))
                && is_noisy_worktree_content_event(&res, &cb_root)
            {
                // An edit inside `dist/`/`target/` arrived while the index reload was still in
                // flight (or waiting to retry after a transient failure); flag it so the reload
                // worker bumps `change_seq` once finished.
                saw_noisy_cb.store(true, Ordering::Release);
            }
        })?;

        #[cfg(target_os = "linux")]
        let watcher_arc = {
            if let Ok(mut dirs) = watched_dirs.lock() {
                let tracked_guard = tracked_noisy.read().ok();
                watch_linux_filtered(&mut watcher, repo_path, &mut dirs, tracked_guard.as_deref())?;
                if let Some(gd) = git_dir_owned.as_deref()
                    && gd.is_dir()
                    && !gd.starts_with(repo_path)
                {
                    watch_linux_git_dir(&mut watcher, gd, &mut dirs);
                }
                if let Some(gc) = git_common_owned.as_deref()
                    && gc.is_dir()
                    && !gc.starts_with(repo_path)
                {
                    watch_linux_git_dir(&mut watcher, gc, &mut dirs);
                }
            }
            let arc = Arc::new(Mutex::new(watcher));
            let _ = watcher_slot.set(Arc::downgrade(&arc));
            spawn_index_reload_if_needed(
                repo_path,
                &tracked_noisy,
                &index_dirty,
                &index_reload_in_flight,
                &index_reload_failures,
                &index_reload_retry_after,
                &saw_noisy_during_reload,
                &change_seq,
                &arc,
                &watched_dirs,
            );
            arc
        };

        #[cfg(not(target_os = "linux"))]
        {
            watcher.watch(repo_path, RecursiveMode::Recursive)?;
            if let Some(gd) = git_dir_owned.as_deref()
                && gd.is_dir()
                && !gd.starts_with(repo_path)
            {
                let _ = watcher.watch(gd, RecursiveMode::Recursive);
            }
            if let Some(gc) = git_common_owned.as_deref()
                && gc.is_dir()
                && !gc.starts_with(repo_path)
            {
                let _ = watcher.watch(gc, RecursiveMode::Recursive);
            }
        }

        Ok(Self {
            #[cfg(target_os = "linux")]
            watcher: watcher_arc,
            #[cfg(not(target_os = "linux"))]
            _watcher: watcher,
            repo_path: root_owned,
            tracked_noisy,
            index_dirty,
            index_reload_in_flight,
            index_reload_failures,
            index_reload_retry_after,
            saw_noisy_during_reload,
            change_seq,
            acked_seq: AtomicU64::new(0),
            meta_seq,
            acked_meta_seq: AtomicU64::new(0),
            last_fired: Mutex::new(Instant::now()),
            refresh_retry_pending: AtomicBool::new(false),
            refresh_retry_failures: AtomicU32::new(0),
            refresh_retry_after: Mutex::new(None),
            #[cfg(target_os = "linux")]
            pending_new_dirs,
            #[cfg(target_os = "linux")]
            pending_removed_dirs,
            #[cfg(target_os = "linux")]
            watched_dirs,
            #[cfg(target_os = "linux")]
            linux_dirs_dirty,
            #[cfg(target_os = "linux")]
            linux_dirs_in_flight,
            #[cfg(target_os = "linux")]
            last_linux_reclaim,
            #[cfg(target_os = "linux")]
            git_dir_owned,
            #[cfg(target_os = "linux")]
            git_common_owned,
        })
    }

    /// Returns the monotonic filesystem change sequence numbers observed so far.
    /// Capture this *before* starting an async repository refresh and pass it to
    /// [`Self::clear_up_to`] (full refresh) or [`Self::clear_worktree_up_to`] (working-tree-only
    /// refresh) on completion so external edits and branch switches are never lost.
    pub fn current_seq(&self) -> WatcherSeq {
        WatcherSeq {
            change: self.change_seq.load(Ordering::Acquire),
            meta: self.meta_seq.load(Ordering::Acquire),
        }
    }

    fn clear_refresh_retry(&self) {
        self.refresh_retry_pending.store(false, Ordering::Release);
        self.refresh_retry_failures.store(0, Ordering::Release);
        if let Ok(mut deadline) = self.refresh_retry_after.lock() {
            *deadline = None;
        }
    }

    /// Schedules an automatic refresh retry after a transient status/snapshot refresh failure
    /// (e.g. `.git/index.lock` held by an external Git process) with bounded exponential backoff,
    /// because `poll_changed()` already consumed the triggering FS sequence number.
    pub fn mark_refresh_failed(&self) {
        let failures = self
            .refresh_retry_failures
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1);
        let delay = refresh_retry_backoff_for_failure(failures);
        self.schedule_refresh_retry_after(delay);
    }

    fn schedule_refresh_retry_after(&self, delay: Duration) {
        if let Ok(mut deadline) = self.refresh_retry_after.lock() {
            *deadline = Some(Instant::now() + delay);
        }
        self.refresh_retry_pending.store(true, Ordering::Release);
    }

    /// Acknowledges all FS events (including `.git/HEAD` / ref changes) up to `seq` and clears
    /// any pending refresh-failure retry backoff.
    pub fn clear_up_to(&self, seq: WatcherSeq) {
        self.clear_refresh_retry();
        self.acked_seq.fetch_max(seq.change, Ordering::AcqRel);
        self.acked_meta_seq.fetch_max(seq.meta, Ordering::AcqRel);
        if self.change_seq.load(Ordering::Acquire) <= seq.change
            && self.meta_seq.load(Ordering::Acquire) <= seq.meta
            && let Ok(mut last) = self.last_fired.lock()
        {
            *last = Instant::now();
        }
    }

    /// Acknowledges ONLY working-tree / `.git/index` events up to `seq.change`, never clearing
    /// pending `.git/HEAD` or ref metadata changes so a fast Stage/Unstage refresh can never
    /// swallow an external branch checkout or commit.
    pub fn clear_worktree_up_to(&self, seq: WatcherSeq) {
        self.clear_refresh_retry();
        self.acked_seq.fetch_max(seq.change, Ordering::AcqRel);
        let meta_pending =
            self.meta_seq.load(Ordering::Acquire) > self.acked_meta_seq.load(Ordering::Acquire);
        if !meta_pending
            && self.change_seq.load(Ordering::Acquire) <= seq.change
            && let Ok(mut last) = self.last_fired.lock()
        {
            *last = Instant::now();
        }
    }

    /// Clears all pending dirty state observed up to now.
    pub fn clear(&self) {
        self.clear_up_to(self.current_seq());
    }

    /// Returns `true` if at least one relevant FS mutation occurred after the last acknowledged
    /// sequence and the cooldown elapsed, OR if a previous refresh failed and its retry backoff
    /// deadline has elapsed. Never runs synchronous Git subprocesses on the caller (UI) thread.
    pub fn poll_changed(&self) -> bool {
        spawn_index_reload_if_needed(
            &self.repo_path,
            &self.tracked_noisy,
            &self.index_dirty,
            &self.index_reload_in_flight,
            &self.index_reload_failures,
            &self.index_reload_retry_after,
            &self.saw_noisy_during_reload,
            &self.change_seq,
            #[cfg(target_os = "linux")]
            &self.watcher,
            #[cfg(target_os = "linux")]
            &self.watched_dirs,
        );

        // On Linux, dispatch any pending directory watch/unwatch/reclaim work strictly on the
        // background worker so `poll_changed()` never blocks the UI thread on `read_dir`,
        // `stat()`, `inotify` syscalls, or watcher mutex locks.
        #[cfg(target_os = "linux")]
        spawn_linux_dir_sync_if_needed(
            &self.repo_path,
            self.git_dir_owned.as_deref(),
            self.git_common_owned.as_deref(),
            &self.tracked_noisy,
            &self.pending_new_dirs,
            &self.pending_removed_dirs,
            &self.watched_dirs,
            &self.watcher,
            &self.last_linux_reclaim,
            &self.linux_dirs_dirty,
            &self.linux_dirs_in_flight,
        );

        let cur = self.change_seq.load(Ordering::Acquire);
        let acked = self.acked_seq.load(Ordering::Acquire);
        let cur_meta = self.meta_seq.load(Ordering::Acquire);
        let acked_meta = self.acked_meta_seq.load(Ordering::Acquire);
        if cur > acked || cur_meta > acked_meta {
            if let Ok(mut last) = self.last_fired.lock() {
                if last.elapsed() < Duration::from_millis(1200) {
                    return false;
                }
                *last = Instant::now();
            }
            self.acked_seq.fetch_max(cur, Ordering::AcqRel);
            self.acked_meta_seq.fetch_max(cur_meta, Ordering::AcqRel);
            // A fresh FS event supersedes any pending retry timer; if this refresh also fails,
            // `mark_refresh_failed()` will arm the next retry slot.
            self.refresh_retry_pending.store(false, Ordering::Release);
            return true;
        }

        if self.refresh_retry_pending.load(Ordering::Acquire) {
            let due = self
                .refresh_retry_after
                .lock()
                .ok()
                .and_then(|d| *d)
                .is_none_or(|deadline| Instant::now() >= deadline);
            if due
                && self
                    .refresh_retry_pending
                    .compare_exchange(true, false, Ordering::AcqRel, Ordering::Acquire)
                    .is_ok()
            {
                if let Ok(mut last) = self.last_fired.lock() {
                    *last = Instant::now();
                }
                return true;
            }
        }

        false
    }
}

fn is_content_change_event(event: &Event) -> bool {
    matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    )
}

#[cfg(test)]
fn should_trigger_refresh(
    res: &notify::Result<Event>,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    should_trigger_refresh_with_tracked(res, repo_root, git_dir, git_common_dir, None)
}

fn should_trigger_refresh_with_tracked(
    res: &notify::Result<Event>,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
    tracked_noisy: Option<&TrackedNoisyPaths>,
) -> bool {
    let Ok(event) = res else {
        // Watcher errors (such as kernel event queue overflows) must trigger a rescan.
        return true;
    };
    // Kernel queue overflow / rescan notifications (e.g. `EventKind::Other` + `Flag::Rescan`)
    // must bypass `is_content_change_event` and `is_noisy` filters so bulk changes are never missed.
    if event.need_rescan() {
        return true;
    }
    if !is_content_change_event(event) {
        return false;
    }
    if event.paths.is_empty() {
        return true;
    }
    !event
        .paths
        .iter()
        .all(|p| is_noisy_path_with_tracked(p, repo_root, git_dir, git_common_dir, tracked_noisy))
}

fn is_git_index_rel(rel: &Path) -> bool {
    let mut comps = rel.components().filter_map(|c| match c {
        Component::Normal(s) => Some(s.to_string_lossy()),
        _ => None,
    });
    matches!((comps.next(), comps.next()), (Some(first), None) if first.eq_ignore_ascii_case("index"))
}

fn is_git_index_event(
    res: &notify::Result<Event>,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    let Ok(event) = res else {
        return true;
    };
    if event.need_rescan() {
        return true;
    }
    // Ignore pure read/access/metadata events on `.git/index` so `git status` or our own
    // `git ls-files` reload never triggers an infinite index-reload feedback loop on Linux.
    if !is_content_change_event(event) {
        return false;
    }
    event.paths.iter().any(|path| {
        if let Some(gd) = git_dir
            && let Some(rel) = strip_root_prefix(path, gd)
        {
            return is_git_index_rel(&rel);
        }
        if let Some(gc) = git_common_dir
            && let Some(rel) = strip_root_prefix(path, gc)
        {
            return is_git_index_rel(&rel);
        }
        if let Some(rel) = strip_root_prefix(path, repo_root)
            && let Some(Component::Normal(first)) = rel.components().next()
            && first.to_string_lossy().eq_ignore_ascii_case(".git")
        {
            let after_git: PathBuf = rel.components().skip(1).collect();
            return is_git_index_rel(&after_git);
        }
        false
    })
}

fn is_git_meta_rel(rel: &Path) -> bool {
    if is_noisy_git_rel(rel) {
        return false;
    }
    let mut comps = rel.components().filter_map(|c| match c {
        Component::Normal(s) => Some(s.to_string_lossy()),
        _ => None,
    });
    match (comps.next(), comps.next()) {
        // Pure index staging writes do not move HEAD or refs.
        (Some(first), None) if first.eq_ignore_ascii_case("index") => false,
        _ => true,
    }
}

/// Strips `root` from `path`, handling Windows `\\?\` verbatim prefixes and case-insensitive
/// drive letters/directory names so noisy build artifacts and `.git/` metadata match reliably.
fn strip_root_prefix(path: &Path, root: &Path) -> Option<PathBuf> {
    if let Ok(rel) = path.strip_prefix(root) {
        return Some(rel.to_path_buf());
    }
    #[cfg(target_os = "windows")]
    {
        let norm = |p: &Path| -> String {
            let s = p.to_string_lossy();
            let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
            stripped.replace('\\', "/").trim_end_matches('/').to_string()
        };
        let p_str = norm(path);
        let r_str = norm(root);
        let p_low = p_str.to_ascii_lowercase();
        let r_low = r_str.to_ascii_lowercase();
        if p_low == r_low {
            return Some(PathBuf::new());
        }
        if p_low.starts_with(&r_low) && p_str.as_bytes().get(r_str.len()) == Some(&b'/') {
            return Some(PathBuf::from(&p_str[r_str.len() + 1..]));
        }
    }
    None
}

fn is_git_meta_path(
    path: &Path,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    if let Some(gd) = git_dir
        && let Some(rel) = strip_root_prefix(path, gd)
    {
        return is_git_meta_rel(&rel);
    }
    if let Some(gc) = git_common_dir
        && let Some(rel) = strip_root_prefix(path, gc)
    {
        return is_git_meta_rel(&rel);
    }
    if let Some(rel) = strip_root_prefix(path, repo_root)
        && let Some(Component::Normal(first)) = rel.components().next()
        && first.to_string_lossy().eq_ignore_ascii_case(".git")
    {
        let after_git: PathBuf = rel.components().skip(1).collect();
        return is_git_meta_rel(&after_git);
    }
    false
}

fn is_git_meta_event(
    res: &notify::Result<Event>,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    let Ok(event) = res else {
        return true;
    };
    if event.need_rescan() || event.paths.is_empty() {
        return true;
    }
    event
        .paths
        .iter()
        .any(|p| is_git_meta_path(p, repo_root, git_dir, git_common_dir))
}

fn is_noisy_git_rel(rel: &Path) -> bool {
    let mut comps = rel.components().filter_map(|c| match c {
        Component::Normal(s) => Some(s.to_string_lossy()),
        _ => None,
    });
    let Some(first) = comps.next() else {
        return false;
    };
    if first.eq_ignore_ascii_case("objects")
        || first.eq_ignore_ascii_case("logs")
        || first.eq_ignore_ascii_case("hedgehog-trash")
    {
        return true;
    }
    if let Some(fname) = rel.file_name().map(|f| f.to_string_lossy())
        && (fname.eq_ignore_ascii_case("FETCH_HEAD")
            || fname.eq_ignore_ascii_case("ORIG_HEAD")
            || fname.to_ascii_lowercase().ends_with(".lock"))
    {
        return true;
    }
    false
}

fn is_noisy_worktree_content_event(res: &notify::Result<Event>, repo_root: &Path) -> bool {
    let Ok(event) = res else {
        return false;
    };
    let is_content_change = matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    );
    if !is_content_change {
        return false;
    }
    event.paths.iter().any(|path| {
        strip_root_prefix(path, repo_root).is_some_and(|rel| {
            let mut comps = rel.components().filter_map(|c| match c {
                Component::Normal(s) => Some(s.to_string_lossy()),
                _ => None,
            });
            let Some(first) = comps.next() else {
                return false;
            };
            if first.eq_ignore_ascii_case(".git") {
                return false;
            }
            is_noisy_worktree_dir(first.as_ref()) || comps.any(|c| is_noisy_worktree_dir(c.as_ref()))
        })
    })
}

fn is_noisy_worktree_dir(name: &str) -> bool {
    if cfg!(target_os = "windows") {
        NOISY_WORKTREE_DIRS
            .iter()
            .any(|noisy| noisy.eq_ignore_ascii_case(name))
    } else {
        NOISY_WORKTREE_DIRS.contains(&name)
    }
}

#[cfg(test)]
fn is_noisy_path(
    path: &Path,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    is_noisy_path_with_tracked(path, repo_root, git_dir, git_common_dir, None)
}

fn is_noisy_path_with_tracked(
    path: &Path,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
    tracked_noisy: Option<&TrackedNoisyPaths>,
) -> bool {
    if let Some(gd) = git_dir
        && let Some(rel) = strip_root_prefix(path, gd)
    {
        return is_noisy_git_rel(&rel);
    }
    if let Some(gc) = git_common_dir
        && let Some(rel) = strip_root_prefix(path, gc)
    {
        return is_noisy_git_rel(&rel);
    }
    if let Some(rel) = strip_root_prefix(path, repo_root) {
        let mut comps = rel.components().filter_map(|c| match c {
            Component::Normal(s) => Some(s.to_string_lossy()),
            _ => None,
        });
        let Some(first) = comps.next() else {
            return false;
        };
        if first.eq_ignore_ascii_case(".git") {
            let after_git: PathBuf = rel.components().skip(1).collect();
            return is_noisy_git_rel(&after_git);
        }
        if is_noisy_worktree_dir(first.as_ref()) || comps.any(|c| is_noisy_worktree_dir(c.as_ref())) {
            // Never suppress auto-refresh for files/directories explicitly tracked in Git's index
            // (such as committed `dist/bundle.js` or `src/target/mod.rs`).
            if tracked_noisy.is_some_and(|t| t.contains_tracked_rel(&rel)) {
                return false;
            }
            return true;
        }
    }
    false
}

#[cfg(target_os = "linux")]
fn watch_linux_git_dir(watcher: &mut RecommendedWatcher, git_dir: &Path, watched: &mut HashSet<PathBuf>) {
    if watched.len() >= MAX_LINUX_WATCHED_DIRS {
        return;
    }
    if !watched.contains(git_dir) && watcher.watch(git_dir, RecursiveMode::NonRecursive).is_ok() {
        watched.insert(git_dir.to_path_buf());
    }
    let refs = git_dir.join("refs");
    if refs.is_dir() && watched.len() < MAX_LINUX_WATCHED_DIRS {
        watch_linux_subtree(watcher, &refs, git_dir, watched, None, false);
    }
    let reftable = git_dir.join("reftable");
    if reftable.is_dir() && watched.len() < MAX_LINUX_WATCHED_DIRS {
        watch_linux_subtree(watcher, &reftable, git_dir, watched, None, false);
    }
}

#[cfg(target_os = "linux")]
fn watch_linux_subtree(
    watcher: &mut RecommendedWatcher,
    root: &Path,
    repo_root: &Path,
    watched: &mut HashSet<PathBuf>,
    tracked_noisy: Option<&TrackedNoisyPaths>,
    filter_noisy_worktree: bool,
) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if watched.len() >= MAX_LINUX_WATCHED_DIRS {
            break;
        }
        if watched.contains(&dir) {
            continue;
        }
        if watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            watched.insert(dir.clone());
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if name_s == ".git" {
                continue;
            }
            let child = entry.path();
            if filter_noisy_worktree
                && is_noisy_path_with_tracked(&child, repo_root, None, None, tracked_noisy)
            {
                continue;
            }
            if watched.contains(&child) {
                continue;
            }
            stack.push(child);
        }
    }
}

#[cfg(target_os = "linux")]
fn watch_linux_filtered(
    watcher: &mut RecommendedWatcher,
    root: &Path,
    watched: &mut HashSet<PathBuf>,
    tracked_noisy: Option<&TrackedNoisyPaths>,
) -> notify::Result<()> {
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    watched.insert(root.to_path_buf());
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        if watched.len() >= MAX_LINUX_WATCHED_DIRS {
            break;
        }
        if dir != root && !watched.contains(&dir) && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok()
        {
            watched.insert(dir.clone());
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() || ft.is_symlink() {
                continue;
            }
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            let child = entry.path();
            if name_s == ".git" {
                watch_linux_git_dir(watcher, &child, watched);
                continue;
            }
            if is_noisy_path_with_tracked(&child, root, None, None, tracked_noisy) {
                continue;
            }
            stack.push(child);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noisy_filter_scopes_to_repo_and_git_roots() {
        let root = Path::new("/tmp/target/my-repo");
        let ext_git = Path::new("/tmp/main-repo/.git/worktrees/my-repo");

        // Ancestor dir named `target` must NOT silence real repo edits
        assert!(!is_noisy_path(
            &root.join("src/main.rs"),
            root,
            Some(ext_git),
            None
        ));
        // User lockfiles in worktree must trigger refresh
        assert!(!is_noisy_path(
            &root.join("Cargo.lock"),
            root,
            Some(ext_git),
            None
        ));
        // Build directories inside worktree ARE noisy
        assert!(is_noisy_path(
            &root.join("target/debug/app"),
            root,
            Some(ext_git),
            None
        ));
        assert!(is_noisy_path(
            &root.join("web/.next/cache/chunk.js"),
            root,
            Some(ext_git),
            None
        ));
        // Internal .git objects/logs/locks are noisy, while HEAD/refs trigger refresh
        assert!(is_noisy_path(&root.join(".git/index.lock"), root, None, None));
        assert!(is_noisy_path(
            &root.join(".git/objects/pack/a.pack"),
            root,
            None,
            None
        ));
        assert!(!is_noisy_path(&root.join(".git/HEAD"), root, None, None));
        assert!(is_noisy_path(
            &ext_git.join("logs/HEAD"),
            root,
            Some(ext_git),
            None
        ));
        assert!(!is_noisy_path(&ext_git.join("HEAD"), root, Some(ext_git), None));
    }

    #[test]
    fn clear_up_to_preserves_events_arriving_during_refresh() {
        let dir = std::env::temp_dir().join(format!("hedgehog_watcher_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let watcher = RepoWatcher::watch(&dir).unwrap();
        // Simulate an initial event before refresh begins
        watcher.change_seq.fetch_add(1, Ordering::Release);
        let refresh_start_seq = watcher.current_seq();
        // Simulate an external file edit occurring WHILE the refresh is running
        watcher.change_seq.fetch_add(1, Ordering::Release);
        // Refresh finishes and acknowledges only events up to `refresh_start_seq`
        watcher.clear_up_to(refresh_start_seq);
        // Force cooldown elapsed and confirm the mid-refresh event was NOT lost
        if let Ok(mut last) = watcher.last_fired.lock() {
            *last = Instant::now() - Duration::from_secs(5);
        }
        assert!(
            watcher.poll_changed(),
            "event arriving during refresh must remain pending after clear_up_to(start_seq)"
        );
        assert!(!watcher.poll_changed());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn overflow_rescan_events_and_watcher_errors_always_trigger_refresh() {
        let root = Path::new("/tmp/my-repo");
        let rescan_event = Event::new(EventKind::Other).set_flag(notify::event::Flag::Rescan);
        assert!(rescan_event.need_rescan());
        assert!(should_trigger_refresh(&Ok(rescan_event), root, None, None));

        // Even a rescan attached to a noisy path must still trigger refresh.
        let rescan_noisy = Event::new(EventKind::Other)
            .add_path(root.join("target/debug/out"))
            .set_flag(notify::event::Flag::Rescan);
        assert!(should_trigger_refresh(&Ok(rescan_noisy), root, None, None));

        // Plain watcher errors must also trigger rescan.
        let err: notify::Result<Event> = Err(notify::Error::generic("queue overflow"));
        assert!(should_trigger_refresh(&err, root, None, None));

        // Non-rescan access events remain ignored.
        let access =
            Event::new(EventKind::Access(notify::event::AccessKind::Any)).add_path(root.join("src/main.rs"));
        assert!(!should_trigger_refresh(&Ok(access), root, None, None));
    }

    #[test]
    fn clear_worktree_up_to_never_swallows_git_head_or_ref_changes() {
        let root = Path::new("/tmp/my-repo");
        let head_event = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(root.join(".git/HEAD"));
        let index_event = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(root.join(".git/index"));
        assert!(is_git_meta_event(&Ok(head_event), root, None, None));
        assert!(!is_git_meta_event(&Ok(index_event), root, None, None));

        let dir = std::env::temp_dir().join(format!("hedgehog_watcher_meta_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let watcher = RepoWatcher::watch(&dir).unwrap();
        // Simulate external `git checkout` bumping both change_seq and meta_seq before Stage runs.
        watcher.change_seq.fetch_add(1, Ordering::Release);
        watcher.meta_seq.fetch_add(1, Ordering::Release);
        let stage_seq = watcher.current_seq();
        // Working-tree-only Stage refresh calls clear_worktree_up_to -> MUST NOT swallow meta_seq!
        watcher.clear_worktree_up_to(stage_seq);
        if let Ok(mut last) = watcher.last_fired.lock() {
            *last = Instant::now() - Duration::from_secs(5);
        }
        assert!(
            watcher.poll_changed(),
            "external .git/HEAD change must stay pending after clear_worktree_up_to"
        );
        assert!(!watcher.poll_changed());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn tracked_dist_and_target_files_trigger_auto_refresh_while_untracked_stay_noisy() {
        let dir = std::env::temp_dir().join(format!("hedgehog_watcher_tracked_{}", uuid::Uuid::new_v4()));
        let engine = crate::GitEngine::init_repo(&dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", k, v]).unwrap();
        }
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join("dist/bundle.js"), "console.log('v1');\n").unwrap();
        std::fs::write(dir.join("target/config.toml"), "mode = 'v1'\n").unwrap();
        engine.stage_all().unwrap();
        engine
            .commit("track dist and target files", false, false)
            .unwrap();

        let tracked = load_tracked_noisy_paths(&dir).expect("index lookup must succeed");
        assert!(tracked.contains_tracked_rel(Path::new("dist/bundle.js")));
        assert!(tracked.contains_tracked_rel(Path::new("target/config.toml")));
        assert!(!tracked.contains_tracked_rel(Path::new("target/debug/app.o")));

        let ev_dist = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(dir.join("dist/bundle.js"));
        let ev_target = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(dir.join("target/config.toml"));
        let ev_build = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(dir.join("target/debug/app.o"));
        let ev_nm = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(dir.join("node_modules/pkg/index.js"));

        assert!(
            should_trigger_refresh_with_tracked(&Ok(ev_dist), &dir, None, None, Some(&tracked)),
            "tracked dist/bundle.js edit must trigger auto-refresh"
        );
        assert!(
            should_trigger_refresh_with_tracked(&Ok(ev_target), &dir, None, None, Some(&tracked)),
            "tracked target/config.toml edit must trigger auto-refresh"
        );
        assert!(
            !should_trigger_refresh_with_tracked(&Ok(ev_build), &dir, None, None, Some(&tracked)),
            "untracked target/debug build artifact must remain filtered"
        );
        assert!(
            !should_trigger_refresh_with_tracked(&Ok(ev_nm), &dir, None, None, Some(&tracked)),
            "untracked node_modules file must remain filtered"
        );

        // Live OS watcher check on tracked `dist/bundle.js`
        let watcher = RepoWatcher::watch(&dir).unwrap();
        watcher.clear();
        std::fs::write(dir.join("dist/bundle.js"), "console.log('v2');\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_change = false;
        while Instant::now() < deadline {
            if let Ok(mut last) = watcher.last_fired.lock() {
                *last = Instant::now() - Duration::from_secs(5);
            }
            if watcher.poll_changed() {
                saw_change = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }
        assert!(
            saw_change,
            "live RepoWatcher must detect edits to Git-tracked dist/bundle.js"
        );

        // Verify `.git/index`-triggered reload runs asynchronously off the caller (UI) thread
        // and updates `tracked_noisy` for a newly tracked `dist/late.js`.
        std::fs::write(dir.join("dist/late.js"), "console.log('late');\n").unwrap();
        engine.stage_file("dist/late.js").unwrap();
        watcher.index_dirty.store(true, Ordering::Release);
        let poll_start = Instant::now();
        let _ = watcher.poll_changed();
        assert!(
            poll_start.elapsed() < Duration::from_millis(500),
            "poll_changed must never synchronously block UI thread on git ls-files"
        );
        let reload_deadline = Instant::now() + Duration::from_secs(5);
        let mut reloaded_late = false;
        while Instant::now() < reload_deadline {
            if let Ok(guard) = watcher.tracked_noisy.read()
                && guard.contains_tracked_rel(Path::new("dist/late.js"))
            {
                reloaded_late = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            reloaded_late,
            "background watcher index reload must pick up newly staged dist/late.js"
        );
        // Wait briefly for worker thread to exit before removing temp dir on Windows.
        let exit_deadline = Instant::now() + Duration::from_secs(2);
        while watcher.index_reload_in_flight.load(Ordering::Acquire) && Instant::now() < exit_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }

        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn newly_tracked_dist_file_detects_very_first_edit_immediately() {
        let dir = std::env::temp_dir().join(format!("hedgehog_watcher_first_{}", uuid::Uuid::new_v4()));
        let engine = crate::GitEngine::init_repo(&dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", k, v]).unwrap();
        }
        std::fs::write(dir.join("README.md"), "init\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("init without dist", false, false).unwrap();

        // Start watching BEFORE `dist/` exists or is tracked.
        let watcher = RepoWatcher::watch(&dir).unwrap();
        assert!(watcher.tracked_noisy.read().unwrap().is_empty());

        // Create and stage `dist/fresh.js`, acknowledge current events, then IMMEDIATELY edit it!
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("dist/fresh.js"), "v1\n").unwrap();
        engine.stage_file("dist/fresh.js").unwrap();
        watcher.clear();
        std::fs::write(dir.join("dist/fresh.js"), "v2-first-edit\n").unwrap();

        let deadline = Instant::now() + Duration::from_secs(5);
        let mut saw_first_edit = false;
        while Instant::now() < deadline {
            if let Ok(mut last) = watcher.last_fired.lock() {
                *last = Instant::now() - Duration::from_secs(5);
            }
            if watcher.poll_changed() {
                saw_first_edit = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
        assert!(
            saw_first_edit,
            "very first edit to newly tracked dist/fresh.js must trigger auto-refresh"
        );
        let exit_deadline = Instant::now() + Duration::from_secs(2);
        while watcher.index_reload_in_flight.load(Ordering::Acquire) && Instant::now() < exit_deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(watcher);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn failed_index_lookup_preserves_tracked_noisy_paths_and_schedules_retry() {
        let dir = std::env::temp_dir().join(format!("hedgehog_watcher_fail_{}", uuid::Uuid::new_v4()));
        let engine = crate::GitEngine::init_repo(&dir, "main").unwrap();
        for (k, v) in [
            ("user.name", "Test"),
            ("user.email", "test@example.com"),
            ("commit.gpgSign", "false"),
        ] {
            engine.run_git(&["config", k, v]).unwrap();
        }
        std::fs::create_dir_all(dir.join("dist")).unwrap();
        std::fs::write(dir.join("dist/bundle.js"), "v1\n").unwrap();
        engine.stage_all().unwrap();
        engine.commit("track dist", false, false).unwrap();

        let initial = load_tracked_noisy_paths(&dir).expect("initial index load must succeed");
        assert!(initial.contains_tracked_rel(Path::new("dist/bundle.js")));

        // 1. Corrupt `.git/index` temporarily -> `load_tracked_noisy_paths` MUST return `None`
        //    (not an empty set!).
        let index_path = dir.join(".git/index");
        let saved_index = std::fs::read(&index_path).unwrap();
        std::fs::write(&index_path, b"CORRUPT").unwrap();
        assert!(
            load_tracked_noisy_paths(&dir).is_none(),
            "failed git ls-files must return None instead of wiping tracked paths"
        );
        std::fs::write(&index_path, &saved_index).unwrap();
        assert!(
            load_tracked_noisy_paths(&dir)
                .expect("restored index must reload cleanly")
                .contains_tracked_rel(Path::new("dist/bundle.js"))
        );

        // 2. `apply_index_reload_result(None, ...)` MUST preserve existing `tracked_noisy`,
        //    preserve `saw_noisy`, apply exponential backoff, and leave `index_dirty == true`.
        let tracked_noisy = Arc::new(RwLock::new(initial));
        let index_dirty = Arc::new(AtomicBool::new(false));
        let failures = Arc::new(AtomicU32::new(0));
        let retry_after: Arc<Mutex<Option<Instant>>> = Arc::new(Mutex::new(None));
        let saw_noisy = Arc::new(AtomicBool::new(true));
        let change_seq = Arc::new(AtomicU64::new(0));
        #[cfg(target_os = "linux")]
        let dummy_watcher = Arc::new(Mutex::new(notify::recommended_watcher(|_| {}).unwrap()));
        #[cfg(target_os = "linux")]
        let dummy_watched = Arc::new(Mutex::new(HashSet::new()));

        let ok = apply_index_reload_result(
            None,
            #[cfg(target_os = "linux")]
            &dir,
            &tracked_noisy,
            &index_dirty,
            &failures,
            &retry_after,
            &saw_noisy,
            &change_seq,
            #[cfg(target_os = "linux")]
            &dummy_watcher,
            #[cfg(target_os = "linux")]
            &dummy_watched,
        );
        assert!(!ok);
        assert_eq!(failures.load(Ordering::Acquire), 1);
        assert_eq!(index_reload_backoff_for_failure(1), Duration::from_millis(500));
        assert_eq!(index_reload_backoff_for_failure(2), Duration::from_millis(1000));
        assert_eq!(index_reload_backoff_for_failure(3), Duration::from_millis(2000));
        assert_eq!(
            index_reload_backoff_for_failure(10),
            Duration::from_millis(15_000)
        );
        assert!(
            tracked_noisy
                .read()
                .unwrap()
                .contains_tracked_rel(Path::new("dist/bundle.js")),
            "failed reload must preserve previously known dist/bundle.js"
        );
        assert!(
            index_dirty.load(Ordering::Acquire),
            "must keep index_dirty for retry"
        );
        assert!(
            retry_after.lock().unwrap().is_some(),
            "must schedule retry backoff"
        );
        assert!(
            saw_noisy.load(Ordering::Acquire),
            "must preserve saw_noisy flag until retry succeeds"
        );

        // 3. Subsequent successful retry resets failure counter, clears retry_after, updates
        //    tracked set, and bumps change_seq!
        let mut recovered = TrackedNoisyPaths::default();
        recovered.insert_git_path("dist/bundle.js");
        recovered.insert_git_path("dist/second.js");
        let ok2 = apply_index_reload_result(
            Some(recovered),
            #[cfg(target_os = "linux")]
            &dir,
            &tracked_noisy,
            &index_dirty,
            &failures,
            &retry_after,
            &saw_noisy,
            &change_seq,
            #[cfg(target_os = "linux")]
            &dummy_watcher,
            #[cfg(target_os = "linux")]
            &dummy_watched,
        );
        assert!(ok2);
        assert_eq!(failures.load(Ordering::Acquire), 0);
        assert!(retry_after.lock().unwrap().is_none());
        assert!(
            tracked_noisy
                .read()
                .unwrap()
                .contains_tracked_rel(Path::new("dist/second.js"))
        );
        assert_eq!(change_seq.load(Ordering::Acquire), 1);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn linux_dir_event_classifier_and_index_filter_skip_file_and_access_noise() {
        let dir = std::env::temp_dir().join(format!("hedgehog_linux_cls_{}", uuid::Uuid::new_v4()));
        let old_dir = dir.join("old_dir");
        let new_dir = dir.join("new_dir");
        let plain_file = dir.join("a.txt");
        let git_index = dir.join(".git").join("index");

        // Regular file Create/Remove must NEVER queue directory maintenance or trigger `stat()`.
        let ev_create_file = Event::new(EventKind::Create(CreateKind::File)).add_path(plain_file.clone());
        let (rem, add) = classify_linux_dir_event(&ev_create_file);
        assert!(rem.is_empty() && add.is_empty());

        let ev_remove_file = Event::new(EventKind::Remove(RemoveKind::File)).add_path(plain_file.clone());
        let (rem, add) = classify_linux_dir_event(&ev_remove_file);
        assert!(rem.is_empty() && add.is_empty());

        // Folder moves/renames must be classified cleanly without synchronous disk I/O.
        let ev_from =
            Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From))).add_path(old_dir.clone());
        let (rem, add) = classify_linux_dir_event(&ev_from);
        assert_eq!(rem, vec![old_dir.clone()]);
        assert!(add.is_empty());

        let ev_to = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To))).add_path(new_dir.clone());
        let (rem, add) = classify_linux_dir_event(&ev_to);
        assert!(rem.is_empty());
        assert_eq!(add, vec![new_dir.clone()]);

        let ev_both = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(old_dir.clone())
            .add_path(new_dir.clone());
        let (rem, add) = classify_linux_dir_event(&ev_both);
        assert_eq!(rem, vec![old_dir.clone()]);
        assert_eq!(add, vec![new_dir.clone()]);

        let ev_any = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Any)))
            .add_path(old_dir.clone())
            .add_path(new_dir.clone());
        let (rem, add) = classify_linux_dir_event(&ev_any);
        assert_eq!(rem, vec![old_dir.clone(), new_dir.clone()]);
        assert_eq!(add, vec![old_dir.clone(), new_dir.clone()]);

        // Pure Access/Metadata reads on `.git/index` (e.g. from `git status` or `git ls-files`)
        // MUST NOT trigger an index reload loop!
        let ev_access =
            Event::new(EventKind::Access(notify::event::AccessKind::Any)).add_path(git_index.clone());
        assert!(
            !is_git_index_event(&Ok(ev_access), &dir, None, None),
            "Access event on .git/index must not trigger reload loop"
        );
        let ev_meta = Event::new(EventKind::Modify(ModifyKind::Metadata(
            notify::event::MetadataKind::Any,
        )))
        .add_path(git_index.clone());
        assert!(
            !is_git_index_event(&Ok(ev_meta), &dir, None, None),
            "Metadata-only event on .git/index must not trigger reload loop"
        );
        let ev_write = Event::new(EventKind::Modify(ModifyKind::Data(
            notify::event::DataChange::Any,
        )))
        .add_path(git_index);
        assert!(
            is_git_index_event(&Ok(ev_write), &dir, None, None),
            "Data write on .git/index must trigger reload"
        );
    }

    #[test]
    fn watcher_auto_retries_after_refresh_failure_and_resets_on_clear() {
        let dir = std::env::temp_dir().join(format!("hedgehog_watch_retry_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let watcher = RepoWatcher::watch(&dir).unwrap();
        watcher.clear();

        // No FS event and no failed refresh -> poll_changed stays false.
        assert!(!watcher.poll_changed());

        // Exponential backoff progression is bounded cleanly.
        assert_eq!(refresh_retry_backoff_for_failure(1), Duration::from_millis(1_500));
        assert_eq!(refresh_retry_backoff_for_failure(2), Duration::from_millis(3_000));
        assert_eq!(refresh_retry_backoff_for_failure(3), Duration::from_millis(6_000));
        assert_eq!(
            refresh_retry_backoff_for_failure(4),
            Duration::from_millis(12_000)
        );
        assert_eq!(
            refresh_retry_backoff_for_failure(5),
            Duration::from_millis(15_000)
        );
        assert_eq!(
            refresh_retry_backoff_for_failure(10),
            Duration::from_millis(15_000)
        );

        // Failed refresh schedules retry after backoff: before deadline -> false; after deadline -> true!
        watcher.mark_refresh_failed();
        assert!(
            !watcher.poll_changed(),
            "retry must wait for backoff deadline before firing"
        );
        // Arm an already-elapsed retry deadline to verify immediate wakeup deterministically.
        watcher.schedule_refresh_retry_after(Duration::from_millis(0));
        assert!(
            watcher.poll_changed(),
            "poll_changed must fire automatic retry once backoff deadline elapses"
        );
        // Firing once disarms pending flag until either a new failure or FS event arrives.
        assert!(!watcher.poll_changed());

        // Successful refresh calling `clear_up_to` resets consecutive failure counter and pending retry.
        watcher.mark_refresh_failed();
        watcher.clear_up_to(watcher.current_seq());
        assert_eq!(watcher.refresh_retry_failures.load(Ordering::Acquire), 0);
        assert!(!watcher.refresh_retry_pending.load(Ordering::Acquire));
        assert!(!watcher.poll_changed());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
