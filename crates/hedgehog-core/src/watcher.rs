use notify::event::ModifyKind;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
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
pub struct RepoWatcher {
    #[cfg(target_os = "linux")]
    watcher: Mutex<RecommendedWatcher>,
    #[cfg(not(target_os = "linux"))]
    _watcher: RecommendedWatcher,
    dirty: Arc<AtomicBool>,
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
        let dirty = Arc::new(AtomicBool::new(false));
        let dirty_cb = Arc::clone(&dirty);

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
            let Ok(event) = res else {
                return;
            };
            // Ignore read/open/access and metadata-only events (such as `git status` stat checks)
            let is_content_change = matches!(
                event.kind,
                EventKind::Create(_)
                    | EventKind::Remove(_)
                    | EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Name(_) | ModifyKind::Any)
            );
            if !is_content_change {
                return;
            }

            // Empty `event.paths` signals a kernel rescan/overflow event — never swallow it.
            let is_noisy = !event.paths.is_empty()
                && event
                    .paths
                    .iter()
                    .all(|p| is_noisy_path(p, &cb_root, cb_git.as_deref(), cb_common.as_deref()));

            #[cfg(target_os = "linux")]
            if matches!(event.kind, EventKind::Create(_))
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

            if !is_noisy {
                dirty_cb.store(true, Ordering::Relaxed);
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
            dirty,
            last_fired: Mutex::new(Instant::now()),
            #[cfg(target_os = "linux")]
            pending_new_dirs,
            #[cfg(target_os = "linux")]
            watched_count,
        })
    }

    /// Clears pending dirty state and resets cooldown (call after manual refreshes so
    /// our own Git index/HEAD writes do not trigger a redundant second refresh).
    pub fn clear(&self) {
        self.dirty.store(false, Ordering::Release);
        if let Ok(mut last) = self.last_fired.lock() {
            *last = Instant::now();
        }
    }

    /// Returns `true` if at least one relevant FS mutation occurred and the cooldown elapsed.
    pub fn poll_changed(&self) -> bool {
        #[cfg(target_os = "linux")]
        self.register_pending_linux_dirs();

        if !self.dirty.load(Ordering::Relaxed) {
            return false;
        }
        if let Ok(mut last) = self.last_fired.lock() {
            if last.elapsed() < Duration::from_millis(1200) {
                return false;
            }
            *last = Instant::now();
        }
        self.dirty.swap(false, Ordering::AcqRel)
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
}
