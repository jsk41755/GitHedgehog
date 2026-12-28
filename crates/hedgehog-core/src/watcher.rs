use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[cfg(target_os = "linux")]
const MAX_LINUX_WATCHED_DIRS: usize = 4096;
#[cfg(target_os = "linux")]
const MAX_PENDING_NEW_DIRS: usize = 256;

const NOISY_WORKTREE_DIRS: &[&str] = &["target", "node_modules", "dist", ".next", ".venv", "__pycache__"];

/// Low-overhead filesystem watcher for automatic repository status/graph refresh.
/// - Uses a lock-free `AtomicBool` flag instead of an unbounded channel so large checkouts
///   never accumulate thousands of queued events.
/// - Ignores read/access/metadata events and noisy internal `.git/` / build artifact writes
///   (relative to the repo/git roots, never filtering ancestor directory names or user lockfiles)
///   so `git status` itself never triggers an infinite refresh feedback loop.
/// - Watches external `git_dir` / `git_common_dir` for linked worktrees and submodules.
/// - On Linux (`inotify`), recursively watches `refs/` and dynamically registers newly created
///   non-noisy directories while capping total watches so `max_user_watches` is never exhausted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WatcherSeq {
    pub change: u64,
    pub meta: u64,
}

pub struct RepoWatcher {
    #[cfg(target_os = "linux")]
    watcher: Mutex<RecommendedWatcher>,
    #[cfg(not(target_os = "linux"))]
    _watcher: RecommendedWatcher,
    change_seq: Arc<AtomicU64>,
    acked_seq: AtomicU64,
    meta_seq: Arc<AtomicU64>,
    acked_meta_seq: AtomicU64,
    last_fired: Mutex<Instant>,
    #[cfg(target_os = "linux")]
    pending_new_dirs: Arc<Mutex<Vec<PathBuf>>>,
    #[cfg(target_os = "linux")]
    watched_count: std::sync::atomic::AtomicUsize,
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

        let root_owned = repo_path.to_path_buf();
        let git_dir_owned = git_dir.map(Path::to_path_buf);
        let git_common_owned = git_common_dir
            .filter(|c| git_dir != Some(*c))
            .map(Path::to_path_buf);

        let cb_root = root_owned.clone();
        let cb_git = git_dir_owned.clone();
        let cb_common = git_common_owned.clone();

        #[cfg(target_os = "linux")]
        let pending_new_dirs: Arc<Mutex<Vec<PathBuf>>> = Arc::new(Mutex::new(Vec::new()));
        #[cfg(target_os = "linux")]
        let cb_pending = Arc::clone(&pending_new_dirs);

        let mut watcher = notify::recommended_watcher(move |res: notify::Result<Event>| {
            #[cfg(target_os = "linux")]
            if let Ok(ref event) = res
                && matches!(event.kind, EventKind::Create(_))
                && let Ok(mut pending) = cb_pending.lock()
            {
                for p in &event.paths {
                    if pending.len() >= MAX_PENDING_NEW_DIRS {
                        break;
                    }
                    if !is_noisy_path(p, &cb_root, cb_git.as_deref(), cb_common.as_deref())
                        && p.symlink_metadata().is_ok_and(|m| m.is_dir() && !m.is_symlink())
                    {
                        pending.push(p.clone());
                    }
                }
            }

            if should_trigger_refresh(&res, &cb_root, cb_git.as_deref(), cb_common.as_deref()) {
                change_seq_cb.fetch_add(1, Ordering::Release);
                if is_git_meta_event(&res, &cb_root, cb_git.as_deref(), cb_common.as_deref()) {
                    meta_seq_cb.fetch_add(1, Ordering::Release);
                }
            }
        })?;

        #[cfg(target_os = "linux")]
        let watched_count = {
            let mut count = watch_linux_filtered(&mut watcher, repo_path)?;
            if let Some(gd) = git_dir_owned.as_deref()
                && gd.is_dir()
                && !gd.starts_with(repo_path)
            {
                count += watch_linux_git_dir(&mut watcher, gd, MAX_LINUX_WATCHED_DIRS.saturating_sub(count));
            }
            if let Some(gc) = git_common_owned.as_deref()
                && gc.is_dir()
                && !gc.starts_with(repo_path)
            {
                count += watch_linux_git_dir(&mut watcher, gc, MAX_LINUX_WATCHED_DIRS.saturating_sub(count));
            }
            std::sync::atomic::AtomicUsize::new(count)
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
            watcher: Mutex::new(watcher),
            #[cfg(not(target_os = "linux"))]
            _watcher: watcher,
            change_seq,
            acked_seq: AtomicU64::new(0),
            meta_seq,
            acked_meta_seq: AtomicU64::new(0),
            last_fired: Mutex::new(Instant::now()),
            #[cfg(target_os = "linux")]
            pending_new_dirs,
            #[cfg(target_os = "linux")]
            watched_count,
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

    /// Acknowledges all FS events (including `.git/HEAD` / ref changes) up to `seq`.
    pub fn clear_up_to(&self, seq: WatcherSeq) {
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
    /// sequence and the cooldown elapsed.
    pub fn poll_changed(&self) -> bool {
        #[cfg(target_os = "linux")]
        self.register_pending_linux_dirs();

        let cur = self.change_seq.load(Ordering::Acquire);
        let acked = self.acked_seq.load(Ordering::Acquire);
        let cur_meta = self.meta_seq.load(Ordering::Acquire);
        let acked_meta = self.acked_meta_seq.load(Ordering::Acquire);
        if cur <= acked && cur_meta <= acked_meta {
            return false;
        }
        if let Ok(mut last) = self.last_fired.lock() {
            if last.elapsed() < Duration::from_millis(1200) {
                return false;
            }
            *last = Instant::now();
        }
        self.acked_seq.fetch_max(cur, Ordering::AcqRel);
        self.acked_meta_seq.fetch_max(cur_meta, Ordering::AcqRel);
        true
    }

    #[cfg(target_os = "linux")]
    fn register_pending_linux_dirs(&self) {
        let dirs: Vec<PathBuf> = match self.pending_new_dirs.lock() {
            Ok(mut q) if !q.is_empty() => std::mem::take(&mut *q),
            _ => return,
        };
        let current = self.watched_count.load(Ordering::Relaxed);
        if current >= MAX_LINUX_WATCHED_DIRS {
            return;
        }
        let Ok(mut watcher) = self.watcher.lock() else {
            return;
        };
        let mut remaining = MAX_LINUX_WATCHED_DIRS.saturating_sub(current);
        let mut added = 0usize;
        for dir in dirs {
            if remaining == 0 {
                break;
            }
            let n = watch_linux_subtree(&mut watcher, &dir, remaining);
            added += n;
            remaining = remaining.saturating_sub(n);
        }
        if added > 0 {
            self.watched_count.fetch_add(added, Ordering::Relaxed);
        }
    }
}

fn should_trigger_refresh(
    res: &notify::Result<Event>,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    let Ok(event) = res else {
        // Watcher errors (such as kernel event queue overflows) must trigger a rescan.
        return true;
    };
    // Kernel queue overflow / rescan notifications (e.g. `EventKind::Other` + `Flag::Rescan`)
    // must bypass `is_content_change` and `is_noisy` filters so bulk changes are never missed.
    if event.need_rescan() {
        return true;
    }
    let is_content_change = matches!(
        event.kind,
        EventKind::Create(_)
            | EventKind::Remove(_)
            | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
    );
    if !is_content_change {
        return false;
    }
    if event.paths.is_empty() {
        return true;
    }
    !event
        .paths
        .iter()
        .all(|p| is_noisy_path(p, repo_root, git_dir, git_common_dir))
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

fn is_git_meta_path(
    path: &Path,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    if let Some(gd) = git_dir
        && let Ok(rel) = path.strip_prefix(gd)
    {
        return is_git_meta_rel(rel);
    }
    if let Some(gc) = git_common_dir
        && let Ok(rel) = path.strip_prefix(gc)
    {
        return is_git_meta_rel(rel);
    }
    if let Ok(rel) = path.strip_prefix(repo_root)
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
    if matches!(first.as_ref(), "objects" | "logs" | "hedgehog-trash") {
        return true;
    }
    if let Some(fname) = rel.file_name().map(|f| f.to_string_lossy())
        && (matches!(fname.as_ref(), "FETCH_HEAD" | "ORIG_HEAD") || fname.ends_with(".lock"))
    {
        return true;
    }
    false
}

fn is_noisy_path(
    path: &Path,
    repo_root: &Path,
    git_dir: Option<&Path>,
    git_common_dir: Option<&Path>,
) -> bool {
    if let Some(gd) = git_dir
        && let Ok(rel) = path.strip_prefix(gd)
    {
        return is_noisy_git_rel(rel);
    }
    if let Some(gc) = git_common_dir
        && let Ok(rel) = path.strip_prefix(gc)
    {
        return is_noisy_git_rel(rel);
    }
    if let Ok(rel) = path.strip_prefix(repo_root) {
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
        if NOISY_WORKTREE_DIRS.contains(&first.as_ref()) {
            return true;
        }
        return comps.any(|c| NOISY_WORKTREE_DIRS.contains(&c.as_ref()));
    }
    false
}

#[cfg(target_os = "linux")]
fn watch_linux_git_dir(watcher: &mut RecommendedWatcher, git_dir: &Path, budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    let mut watched = 0usize;
    if watcher.watch(git_dir, RecursiveMode::NonRecursive).is_ok() {
        watched += 1;
    }
    let refs = git_dir.join("refs");
    if refs.is_dir() && watched < budget {
        watched += watch_linux_subtree(watcher, &refs, budget - watched);
    }
    watched
}

#[cfg(target_os = "linux")]
fn watch_linux_subtree(watcher: &mut RecommendedWatcher, root: &Path, budget: usize) -> usize {
    if budget == 0 {
        return 0;
    }
    let mut stack = vec![root.to_path_buf()];
    let mut watched = 0usize;
    while let Some(dir) = stack.pop() {
        if watched >= budget {
            break;
        }
        if watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            watched += 1;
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
            if NOISY_WORKTREE_DIRS.contains(&name_s.as_ref()) || name_s == ".git" {
                continue;
            }
            stack.push(entry.path());
        }
    }
    watched
}

#[cfg(target_os = "linux")]
fn watch_linux_filtered(watcher: &mut RecommendedWatcher, root: &Path) -> notify::Result<usize> {
    watcher.watch(root, RecursiveMode::NonRecursive)?;
    let mut stack = vec![root.to_path_buf()];
    let mut watched = 1usize;

    while let Some(dir) = stack.pop() {
        if watched >= MAX_LINUX_WATCHED_DIRS {
            break;
        }
        if dir != root && watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
            watched += 1;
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
            if NOISY_WORKTREE_DIRS.contains(&name_s.as_ref()) {
                continue;
            }
            let child = entry.path();
            if name_s == ".git" {
                watched +=
                    watch_linux_git_dir(watcher, &child, MAX_LINUX_WATCHED_DIRS.saturating_sub(watched));
                continue;
            }
            stack.push(child);
        }
    }
    Ok(watched)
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
}
